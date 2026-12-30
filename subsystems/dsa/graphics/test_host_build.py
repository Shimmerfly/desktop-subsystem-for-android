"""Tests for the standalone host gfxstream renderer build scripts and CMake glue."""

import shutil
import subprocess
import unittest
from pathlib import Path


HERE = Path(__file__).resolve().parent
# The host renderer and the headers it shares with the guest driver, in the shared core.
RENDERER = HERE.parents[2] / "dsx/hal/graphics/renderer"
INCLUDE = HERE.parents[2] / "dsx/hal/graphics/include"
BUILD_SCRIPT = RENDERER / "build.ps1"
FETCH_SCRIPT = RENDERER / "fetch.ps1"
CMAKE_FILE = RENDERER / "CMakeLists.txt"


class HostGraphicsBuildTests(unittest.TestCase):
    def test_pr3_host_build_script_invokes_cmake_for_gfxstream_backend(self):
        script = BUILD_SCRIPT.read_text(encoding="utf-8")
        self.assertIn("Ninja", script)
        self.assertIn("clang-cl", script)
        self.assertIn("dist_host_gfxstream", script)
        # What ships is the static library dsa-gfx.exe links, with its link list; the shared
        # library is built only for the renderer's tests, into a folder of its own.
        self.assertIn('"lib/dsx_gfx_backend.lib"', script)
        self.assertIn('"lib/dsx_gfx_backend.link"', script)
        self.assertIn("dist_host_gfxstream_test_library", script)
        self.assertIn('"test/gfxstream_backend.dll"', script)
        self.assertNotIn("bin/gfxstream_backend.dll", script)

    def test_pr3_host_build_keeps_the_renderers_symbols_in_the_static_library(self):
        # A crash in the renderer or in the GPU driver it calls is only readable with them. The
        # static library is linked into dsa-gfx.exe in another job, where a compile-time PDB
        # would not be found, so each object carries its own, in full on Windows, and
        # dsa-gfx.exe's PDB is written from them. macOS and Linux keep line tables only.
        script = BUILD_SCRIPT.read_text(encoding="utf-8")
        self.assertIn('$DebugInformationFormat = "Embedded"', script)
        self.assertNotIn('"ProgramDatabase"', script)
        self.assertIn("CMAKE_MSVC_DEBUG_INFORMATION_FORMAT=$DebugInformationFormat", script)
        cmake = CMAKE_FILE.read_text(encoding="utf-8")
        self.assertIn("set(DSX_GFX_DEBUG_INFO -gline-tables-only)", cmake)
        self.assertIn('AND NOT CMAKE_CXX_SIMULATE_ID STREQUAL "MSVC")', cmake)
        self.assertIn("set(DSX_GFX_DEBUG_INFO -g1)", cmake)
        self.assertLess(cmake.index("add_compile_options(${DSX_GFX_DEBUG_INFO})"),
                        cmake.index('add_subdirectory("${AEMU_DIR}" aemu_build)'))
        build_rs = (HERE.parent / "host" / "platform" / "windows" / "build.rs").read_text(
            encoding="utf-8")
        self.assertIn('for arg in ["/DEBUG", "/OPT:REF", "/OPT:ICF"]', build_rs)

    def test_pr3_the_renderer_is_one_static_library_that_dsa_gfx_links(self):
        cmake = CMAKE_FILE.read_text(encoding="utf-8")
        # The same files the shared library is linked from: gfxstream's entry points, DSA's,
        # and every static library they link.
        self.assertIn("add_library(dsx_gfx_renderer STATIC", cmake)
        self.assertIn('"${GFXSTREAM_DIR}/host/render_api.cpp"', cmake)
        self.assertIn('"${GFXSTREAM_DIR}/host/virtio-gpu-gfxstream-renderer.cpp"', cmake)
        self.assertIn("gfxstream_backend_static)", cmake)
        # Compiled with the definitions of gfxstream's own folder, and exporting nothing.
        self.assertIn('get_directory_property(GFXSTREAM_HOST_DEFINITIONS DIRECTORY "${GFXSTREAM_DIR}/host" COMPILE_DEFINITIONS)', cmake)
        self.assertIn("DSX_GFX_STATIC)", cmake)
        header = (RENDERER / "dsx_gfx_backend.h").read_text(encoding="utf-8")
        self.assertIn("#if defined(DSX_GFX_STATIC)\n#define DSX_GFX_EXPORT\n", header)
        # Merged into one archive, with the system libraries it needs listed beside it; a
        # shared library in the closure stops the build.
        self.assertIn("dsx_gfx_collect(dsx_gfx_renderer)", cmake)
        self.assertIn('"${DIST_DIR}/lib/dsx_gfx_backend.link"', cmake)
        self.assertIn('"/OUT:${DSX_GFX_ARCHIVE}"', cmake)
        self.assertIn("-static -no_warning_for_no_symbols", cmake)
        self.assertIn('"${CMAKE_AR}\\" -M <', cmake)
        self.assertIn("which would have to ship beside the renderer program", cmake)
        # What the build makes by default is the archive; the shared library is a separate
        # target for the tests.
        dist = cmake[cmake.index("add_custom_target(dist_host_gfxstream ALL"):]
        dist = dist[:dist.index("\n)\n")]
        self.assertNotIn("TARGET_FILE:gfxstream_backend", dist)
        self.assertIn("add_custom_target(dist_host_gfxstream_test_library", cmake)
        for script in (RENDERER / "build.sh", RENDERER / "build-macos.sh"):
            text = script.read_text(encoding="utf-8")
            self.assertIn('library="$out/dist/lib/libdsx_gfx_backend.a"', text)
            self.assertIn("--test-library", text)

    def test_pr3_dsa_gfx_alone_links_the_renderer(self):
        sys_dir = RENDERER / "sys"
        build = (sys_dir / "build.rs").read_text(encoding="utf-8")
        self.assertIn("DSX_GFX_BACKEND_DIR", build)
        self.assertIn('"dsx_gfx_backend.lib"', build)
        self.assertIn('"libdsx_gfx_backend.a"', build)
        rule = (sys_dir / "link_renderer.rs").read_text(encoding="utf-8")
        self.assertIn("cargo:rustc-link-arg-bin={program}={arg}", rule)
        self.assertIn("cargo:rustc-link-arg-tests={arg}", rule)
        self.assertNotIn("cargo:rustc-link-lib", rule)
        self.assertNotIn("cargo:rustc-link-lib", build)
        lib = (sys_dir / "src" / "lib.rs").read_text(encoding="utf-8")
        # The table naming the renderer's symbols is made by a macro, so it is compiled into
        # dsa-gfx and the tests that expand it, never into this crate: an object of this crate
        # holding it would make every other program that uses the crate (the service, the
        # window manager) need those symbols in its link.
        self.assertIn('#[cfg(feature = "link")]\n#[macro_export]\nmacro_rules! linked {', lib)
        self.assertNotIn('extern "C" {', lib[:lib.index("macro_rules! linked {")])
        self.assertNotIn("pub fn linked()", lib)
        for host in ("windows", "linux", "macos"):
            platform = HERE.parent / "host" / "platform" / host
            with self.subTest(host):
                build_rs = (platform / "build.rs").read_text(encoding="utf-8")
                self.assertIn('include!("../../../../../dsx/hal/graphics/renderer/sys/link_renderer.rs");',
                              build_rs)
                # The shared core's rule links the program DSA names: dsa-gfx.
                self.assertIn('link_renderer("dsa-gfx")', build_rs)
                self.assertIn('gfxstream = ["dsx-gfx-sys/link"]',
                              (platform / "Cargo.toml").read_text(encoding="utf-8"))
                main = (platform / "src" / "bin" / "dsa-gfx.rs").read_text(encoding="utf-8")
                self.assertIn("Some(dsx_gfx_sys::linked!())", main)
                # The run-time loading is gone: no library is opened or looked up.
                for source in (platform / "src").rglob("*.rs"):
                    text = source.read_text(encoding="utf-8")
                    for loader in ("LoadLibraryW(wide_path", "GFXSTREAM_BACKEND_PATH",
                                   'b"dsx_gfx_init\\0"', 'symbol(library, "dsx_gfx_init")',
                                   "libgfxstream_backend", "gfxstream_backend.dll"):
                        self.assertNotIn(loader, text, source)

    def test_pr3_host_cmake_glue_enforces_vulkan_and_standalone_aemu(self):
        cmake = CMAKE_FILE.read_text(encoding="utf-8")
        self.assertIn("VK_USE_PLATFORM_WIN32_KHR", cmake)
        self.assertIn("AEMU_COMMON_BUILD_CONFIG", cmake)
        self.assertIn("add_library(flatbuffers INTERFACE)", cmake)
        self.assertIn("add_library(libdrm_headers INTERFACE)", cmake)
        self.assertIn("add_library(gfxstream_egl_headers INTERFACE)", cmake)
        self.assertIn("emugl_config_stub.cpp", cmake)
        self.assertIn("add_custom_target(dist_host_gfxstream", cmake)

    def test_pr3_host_fetch_script_pins_upstream_and_dependencies(self):
        script = FETCH_SCRIPT.read_text(encoding="utf-8")
        self.assertIn("d047a57228332d995d36600792fa9ccc26cf8ae6", script)
        self.assertIn("3ff20aed307f55bc4ae865373d07bf76c9efa43c", script)
        self.assertIn("https://android.googlesource.com/platform/external/angle", script)

    def test_fr3_host_fetch_applies_the_patch_that_lends_out_the_vulkan_queue(self):
        script = FETCH_SCRIPT.read_text(encoding="utf-8")
        self.assertIn('"0004-*.patch"', script)
        # The script is in dsx/hal/graphics/renderer, four levels below the repository root.
        self.assertIn('"$PSScriptRoot/../../../.."', script)
        self.assertIn("throw", script)
        patch = (HERE.parents[2] / "patches" / "gfxstream" / "0004-expose-the-vulkan-queue-to-the-host-backend.patch")
        text = patch.read_text(encoding="utf-8")
        self.assertIn("host/vulkan/VkCommonOperations.h", text)
        self.assertIn("getQueueLock", text)

    def test_pr3_host_renderer_can_be_asked_for_the_gpu_that_drives_the_display(self):
        script = FETCH_SCRIPT.read_text(encoding="utf-8")
        self.assertIn('"0007-*.patch"', script)
        patch = (HERE.parents[2] / "patches" / "gfxstream" / "0007-select-the-gpu-the-embedder-asks-for.patch")
        text = patch.read_text(encoding="utf-8")
        self.assertIn("host/vulkan/VkCommonOperations.cpp", text)
        self.assertIn("idProps.deviceLUID, preference.luid, VK_LUID_SIZE", text)
        self.assertIn("void setGpuPreference(const GpuPreference& preference)", text)
        header = (RENDERER / "dsx_gfx_backend.h").read_text(encoding="utf-8")
        self.assertIn("dsx_gfx_select_gpu", header)
        self.assertIn("dsx_gfx_get_gpu_info", header)
        source = (RENDERER / "dsx_gfx_backend.cpp").read_text(encoding="utf-8")
        self.assertIn("gfxstream::vk::setGpuPreference(preference)", source)
        self.assertIn("gfxstream::vk::gpuPreferenceMatched()", source)

    def test_fr4_destroying_a_color_buffer_never_waits_for_the_gpu_queue(self):
        # A resize makes the guest destroy and create ColorBuffers for every size step. The
        # destroy runs under the renderer's FrameBuffer lock, which every creation needs, so
        # a destroy that waits for the queue to go idle stalls the guest's allocator.
        script = FETCH_SCRIPT.read_text(encoding="utf-8")
        self.assertIn('"0009-*.patch"', script)
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0009-free-vulkan-resources-without-waiting-for-the-queue.patch")
        text = patch.read_text(encoding="utf-8")
        self.assertIn("host/vulkan/VkCommonOperations.cpp", text)
        removed = [line for line in text.splitlines() if line.startswith("-")]
        added = [line for line in text.splitlines() if line.startswith("+")]
        # Both waits leave the teardown paths; the only wait left is the fallback when no
        # fence can be submitted.
        self.assertEqual(sum("vkQueueWaitIdle" in line for line in removed), 2)
        self.assertEqual(sum("vkQueueWaitIdle" in line for line in added), 1)
        self.assertIn("+        result = vk->vkQueueSubmit(mQueue, 0, nullptr, resource.fence);",
                      text)
        self.assertIn("vkGetFenceStatus(mDevice, it->fence)", text)
        # Nothing retired outlives the device.
        self.assertIn("+    freeRetiredLocked(/*wait=*/true);", text)

    def test_fr4_an_image_release_is_answered_once_the_gpu_has_finished(self):
        # The guest has no fences from the host, so the answer to a release is all that says the
        # image is ready. Upstream answers once the release is queued, the guest then composes
        # the buffer before the app's drawing has run, and a buffer new to a resize shows black.
        script = FETCH_SCRIPT.read_text(encoding="utf-8")
        self.assertIn('"0010-*.patch"', script)
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0010-answer-an-image-release-once-the-gpu-has-finished.patch")
        lines = patch.read_text(encoding="utf-8").splitlines()
        added = "\n".join(line for line in lines if line.startswith("+"))

        # The entry point the guest's waiting call reaches waits, and only after a release that
        # was queued; the guest's other, fenced entry point calls the implementation directly.
        self.assertIn("mImpl->waitForImageRelease(image);", added)
        self.assertIn("if (result == VK_SUCCESS) {", added)
        self.assertNotIn("AsyncGOOGLE", patch.read_text(encoding="utf-8"))

        # The wait is on what the release's own fence completes, and outside the decoder's lock:
        # the lock's scope closes before it, so another app's commands are not held up.
        wait = added[added.index("void waitForImageRelease"):]
        self.assertIn("latestRelease()", wait)
        self.assertLess(wait.index("std::lock_guard<std::mutex> lock(mMutex);"),
                        wait.index("release->wait();"))
        between = wait[wait.index("latestRelease()"):wait.index("release->wait();")]
        self.assertIn("+        }", between)

    def test_fr3_each_display_is_copied_into_its_window_on_the_gpu(self):
        header = (RENDERER / "dsx_gfx_backend.h").read_text(encoding="utf-8")
        self.assertIn("dsx_gfx_set_display_callbacks2", header)
        self.assertIn("dsx_gfx_get_adapter_luid", header)
        source = (RENDERER / "dsx_gfx_display.mingw.cpp").read_text(encoding="utf-8")
        # The frame goes into the window's Direct3D texture without a trip through the CPU.
        self.assertIn("VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT", source)
        self.assertIn("vkCmdBlitImage", source)
        # On Windows, that is: the Linux and macOS presentation reads a frame back only where the
        # desktop takes no GPU buffers.
        windows = source
        self.assertNotIn("readColorBuffer", windows)
        self.assertIn("setDisplayColorBuffer", source)
        self.assertIn("dsx_gfx_display.mingw.cpp", CMAKE_FILE.read_text(encoding="utf-8"))

    def test_fr3_each_host_presents_frames_from_its_own_file(self):
        # Windows copies into Direct3D textures; Linux and macOS share the presentation that
        # hands frames over as dmabufs or pixels, and macOS adds its IOSurfaces. The shared
        # files name no host, and the build picks the files of the host it builds for.
        for name in ("dsx_gfx_display_common.h", "dsx_gfx_display_presenter.h",
                     "dsx_gfx_display_presenter.cpp"):
            source = (RENDERER / name).read_text(encoding="utf-8")
            for host in ("_WIN32", "__APPLE__", "__linux__"):
                self.assertNotIn(host, source, name)
        self.assertFalse((RENDERER / "dsx_gfx_display.cpp").exists())
        macos = (RENDERER / "dsx_gfx_display.macos.cpp").read_text(encoding="utf-8")
        self.assertIn("CFRelease(import.surface);", macos)
        linux = (RENDERER / "dsx_gfx_display.linux.cpp").read_text(encoding="utf-8")
        self.assertIn("dsx_gfx_set_display_iosurface_callbacks(", linux)
        cmake = CMAKE_FILE.read_text(encoding="utf-8")
        hosts = cmake[cmake.index("if(WIN32)\n    list(APPEND DSX_GFX_SOURCES"):]
        windows = hosts[:hosts.index("elseif(APPLE)")]
        apple = hosts[hosts.index("elseif(APPLE)"):hosts.index("else()")]
        others = hosts[hosts.index("else()"):hosts.index("endif()")]
        self.assertIn("dsx_gfx_display.mingw.cpp", windows)
        self.assertNotIn("dsx_gfx_display_presenter.cpp", windows)
        for part, own in ((apple, "dsx_gfx_display.macos.cpp"),
                          (others, "dsx_gfx_display.linux.cpp")):
            self.assertIn("dsx_gfx_display_presenter.cpp", part)
            self.assertIn(own, part)
            self.assertNotIn("dsx_gfx_display.mingw.cpp", part)

    def test_nfr2_a_display_that_lost_its_window_lets_its_texture_go_at_once(self):
        source = (RENDERER / "dsx_gfx_display.mingw.cpp").read_text(encoding="utf-8")
        windows = source
        # Windows has a real forget, not a stub: the import is destroyed on the next pass.
        self.assertNotIn("dsx_gfx_forget_display(uint32_t) {}", windows)
        self.assertIn("dsx_gfx_forget_display(uint32_t display_id)", windows)
        self.assertIn("presenter->forget.empty()", windows)
        self.assertIn("presenter->targets.forget(", windows)

    def test_fr58_each_texture_of_a_window_is_imported_once(self):
        source = (RENDERER / "dsx_gfx_display.mingw.cpp").read_text(encoding="utf-8")
        present = source[source.index("Copied present("):source.index("void present_read_back(")]
        # The window's textures take turns, and one is imported only when it is not held yet.
        # A handle the window manager let go of is dropped before its value is looked up again.
        answer = present.index("presenter.target_cb(")
        dropped = present.index("drop_let_go(*emu, presenter);")
        found = present.index("presenter.targets.find(display_id, handle)")
        imported = present.index("import_target(")
        said = present.index("frames go to a new")
        self.assertTrue(answer < dropped < found < imported < said)
        self.assertEqual(present.count("import_target("), 1)
        self.assertIn("presenter.targets.device_lost();", source)
        # How many a window has is the window manager's to say: no number stands here.
        textures = (RENDERER / "dsx_window_textures.h").read_text(encoding="utf-8")
        self.assertNotIn("constexpr", textures)

    def test_nfr2_the_renderer_says_what_its_vulkan_memory_holds(self):
        header = (RENDERER / "dsx_gfx_backend.h").read_text(encoding="utf-8")
        self.assertIn("dsx_gfx_get_memory_stats(dsx_gfx_memory_stats* stats)", header)
        source = (RENDERER / "dsx_gfx_memory.cpp").read_text(encoding="utf-8")
        # Every allocation and free of each device dispatch table (the renderer's and every
        # guest's) is counted by kind.
        self.assertIn("dispatch->vkAllocateMemory = counted_allocate;", source)
        self.assertIn("dispatch->vkFreeMemory = counted_free;", source)
        self.assertIn("VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT", source)
        backend = (RENDERER / "dsx_gfx_backend.cpp").read_text(encoding="utf-8")
        self.assertIn("dsx_gfx_memory_install();", backend)
        self.assertIn("dsx_gfx_memory_uninstall();", backend)
        # A process is counted once its ID has gone out and uncounted when its pipe closes; a
        # process whose ID never went out was never counted, so that path has no end to count.
        self.assertEqual(backend.count("dsx_gfx_memory_process_started();"), 1)
        self.assertEqual(backend.count("dsx_gfx_memory_process_ended();"), 1)
        self.assertIn("dsx_gfx_memory.cpp", CMAKE_FILE.read_text(encoding="utf-8"))

    def test_nfr1_the_renderer_says_whose_its_vulkan_memory_is(self):
        header = (RENDERER / "dsx_gfx_backend.h").read_text(encoding="utf-8")
        self.assertIn("dsx_gfx_get_memory_owners(dsx_gfx_memory_owners* owners)", header)
        source = (RENDERER / "dsx_gfx_memory.cpp").read_text(encoding="utf-8")
        owners = source[source.index("dsx_gfx_get_memory_owners(dsx_gfx_memory_owners* out)"):]
        # The renderer's own device (its color buffers and window textures) against every guest
        # process's device, read under the same lock as the count.
        self.assertIn("const VkDevice own = emu ? emu->getDevice() : VK_NULL_HANDLE;", owners)
        self.assertIn("if (key.first == own) {", owners)
        self.assertIn("std::lock_guard<std::mutex> lock(s_mutex);", owners)

    def test_fr4_only_the_region_a_frame_fills_is_copied(self):
        source = (RENDERER / "dsx_gfx_display.mingw.cpp").read_text(encoding="utf-8")
        # The guest's buffers keep their size while a window is resized; the display's size
        # says how much of the buffer the frame fills, and only that is copied and shown.
        self.assertIn("operations.getDisplayPose", source)
        # In bands of rows of the region, none past the frame (dsx_copy_bands.h).
        self.assertIn("dsx::copy_bands(content_width, content_height);", source)
        self.assertIn("region.srcOffsets[1] = {copy_width, bottom, 1};", source)
        # Below the rows of the window that the host leaves above the frame.
        self.assertIn("region.dstOffsets[1] = {copy_width, bottom + below, 1};", source)
        # The frame goes to the window as the guest named its display, which also says whether it
        # holds a secure layer.
        self.assertIn(
            "presenter.frame_cb(presenter.context, frame.shown_as, content_width, content_height + above);",
            source,
        )

    def test_fr27_host_renderer_builds_for_arm64_windows(self):
        script = BUILD_SCRIPT.read_text(encoding="utf-8")
        # The platform picks the Visual Studio environment and the compiler's target, and
        # an ARM64 build on an x64 machine is a cross build.
        self.assertIn('[ValidateSet("x64", "ARM64")]', script)
        self.assertIn("vcvarsarm64.bat", script)
        self.assertIn("vcvarsamd64_arm64.bat", script)
        self.assertIn("aarch64-pc-windows-msvc", script)
        fetch = FETCH_SCRIPT.read_text(encoding="utf-8")
        self.assertIn('"0011-*.patch"', fetch)
        self.assertIn('Join-Path $RepoRoot "patches/aemu"', fetch)
        aemu = (HERE.parents[2] / "patches" / "aemu" /
                "0001-yield-without-the-x86-pause-instruction.patch").read_text(encoding="utf-8")
        self.assertIn("-    _mm_pause();", aemu)
        self.assertIn("+    YieldProcessor();", aemu)
        gfx = (HERE.parents[2] / "patches" / "gfxstream" /
               "0011-build-and-spin-on-arm64-windows.patch").read_text(encoding="utf-8")
        self.assertIn("+                        __builtin_arm_yield();", gfx)
        self.assertIn('+        setIcdPaths("lvp_icd.aarch64.json");', gfx)


    def test_pr3_renderer_frees_only_what_a_failed_vulkan_start_made(self):
        # Without a usable Vulkan driver the emulation is dropped half built, and its
        # destructor used to call through the device dispatch it never got.
        for script in (FETCH_SCRIPT, RENDERER / "fetch.sh"):
            self.assertIn("0012", script.read_text(encoding="utf-8"))
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0012-survive-a-host-without-a-vulkan-driver.patch").read_text(encoding="utf-8")
        self.assertIn("+    if (mDvk && mDevice != VK_NULL_HANDLE) {", patch)
        self.assertIn("+    if (mGvk && mInstance != VK_NULL_HANDLE) {", patch)

    def test_nfr5_finished_vulkan_garbage_is_destroyed_not_leaked(self):
        # The v0.1.9 renderer log said "had a waitable pending for -21043 milliseconds.
        # Leaking object." for fences whose work had finished: garbage is looked at only when
        # the device is used, and an entry older than five seconds was leaked whatever its
        # state, its age printed with the sign turned round.
        for script in (FETCH_SCRIPT, RENDERER / "fetch.sh"):
            self.assertIn("0016", script.read_text(encoding="utf-8"))
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0016-destroy-vulkan-garbage-whose-work-finished.patch").read_text(encoding="utf-8")
        self.assertIn("+            if (pendingGarbage.timepoint < old && !IsDone(pendingGarbage.waitable)) {", patch)
        self.assertIn("+                    now - pendingGarbage.timepoint);", patch)

    def test_nfr5_a_shared_color_buffer_opened_before_it_is_made_is_not_an_error(self):
        # Every guest process opens a gralloc buffer's shared ColorBuffer (top bit set) and
        # creates it when the open fails, so the v0.1.9 log was full of "openColorBuffer cb
        # handle -2147483645 not found" errors that were not errors.
        for script in (FETCH_SCRIPT, RENDERER / "fetch.sh"):
            self.assertIn("0017", script.read_text(encoding="utf-8"))
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0017-open-a-shared-color-buffer-without-an-error-when-it-is-new.patch").read_text(encoding="utf-8")
        self.assertIn("+            if (!(p_colorbuffer & 0x80000000u)) {", patch)
        header = (INCLUDE / "dsx_shared_color_buffer.h").read_text(encoding="utf-8")
        self.assertIn("#define DSX_SHARED_COLOR_BUFFER_BIT 0x80000000u", header)

    def test_nfr5_a_release_fence_the_gpu_has_not_signaled_is_never_used_again(self):
        # v0.2.1 on an Intel Arc GPU: "VkAndroidNativeBuffer.cpp:893: Timeout when waiting for
        # the Qsri fence." The timed-out fence went back to the pool still pending, and the
        # next release reset it and submitted with it again.
        for script in (FETCH_SCRIPT, RENDERER / "fetch.sh"):
            self.assertIn("0018", script.read_text(encoding="utf-8"))
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0018-leave-a-release-fence-the-gpu-has-not-signaled.patch").read_text(encoding="utf-8")
        self.assertIn("+                mQsriWaitFencePool->abandonFence(qsriFence);", patch)
        self.assertIn("+                emu->suspectDeviceLost();", patch)
        self.assertIn("-                VK_ANB_ERR(\"Timeout when waiting for the Qsri fence.\");", patch)

    def test_pr4_a_yuv_buffer_a_guest_cpu_writes_gets_a_yuv_colorbuffer(self):
        # Image test run 42724126311: every decoder's pictures showed green on screen, since
        # a YUV gralloc buffer had an RGBA ColorBuffer nothing wrote.
        for script in (FETCH_SCRIPT, RENDERER / "fetch.sh"):
            self.assertIn("0019", script.read_text(encoding="utf-8"))
        patch = next((HERE.parents[2] / "patches" / "gfxstream").glob("0019-*.patch")).read_text(encoding="utf-8")
        self.assertIn("+bool FrameBuffer::updateColorBufferFromDsaPackedYuv(", patch)
        self.assertIn("+bool VkEmulation::supportsYuvColorBuffer(", patch)

    def test_nfr5_a_frame_copy_into_a_task_window_never_waits_without_an_end(self):
        # A copy the GPU did not finish in a second was waited for with UINT64_MAX, so a hung
        # GPU held the renderer's device, and every task window's frames, until Windows reset
        # it.
        display = "".join(
            (RENDERER / name).read_text(encoding="utf-8")
            for name in ("dsx_gfx_display_common.h", "dsx_gfx_display.mingw.cpp",
                         "dsx_gfx_display_presenter.cpp", "dsx_gfx_display.linux.cpp",
                         "dsx_gfx_display.macos.cpp"))
        self.assertNotIn("UINT64_MAX", display)
        # Each band of a copy is waited for on its own: on Windows in the frame copy, on Linux
        # and macOS in the one copy the dmabuf and IOSurface paths share.
        self.assertEqual(display.count("finish_copy(*emu, presenter.fence, &took_ns)"), 0)
        self.assertEqual(display.count("finish_copy(*emu, presenter.fence, &band_ns)"), 1)
        self.assertEqual(display.count("finish_copy(emu, presenter.fence, &band_ns)"), 1)
        tests = (HERE.parents[2] / "subsystems/dsa/graphics/tests/test.sh").read_text(encoding="utf-8")
        self.assertIn("copy_wait_test.cpp", tests)

    def test_nfr5_no_copy_into_a_task_window_is_one_gpu_job_past_two_megapixels(self):
        # The owner's GPU was reset on 2026-11-12 just after a window was maximized to
        # 2880x1800 on a 200% monitor and back. Each band is a submission of its own, waited
        # for before the next, and the wait ends the moment the device is found lost.
        windows = (RENDERER / "dsx_gfx_display.mingw.cpp").read_text(encoding="utf-8")
        display = (RENDERER / "dsx_gfx_display_common.h").read_text(encoding="utf-8")
        self.assertIn('#include "dsx_gfx_display_common.h"', windows)
        self.assertIn('#include "dsx_copy_bands.h"', display)
        self.assertIn("for (size_t band = 0; band < bands.size(); ++band) {", windows)
        loop = windows[windows.index("for (size_t band = 0;"):]
        self.assertLess(loop.index("vkQueueSubmit"), loop.index("finish_copy("))
        self.assertIn("[&] { return !emu.deviceUsable(); }, timeout_ns);", display)
        cmake = CMAKE_FILE.read_text(encoding="utf-8")
        self.assertIn('target_include_directories(gfxstream_backend PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../include")', cmake)
        tests = (HERE.parents[2] / "subsystems/dsa/graphics/tests/test.sh").read_text(encoding="utf-8")
        self.assertIn("copy_bands_test.cpp", tests)

    def test_nfr5_linux_and_macos_copies_into_a_task_window_are_cut_into_bounded_jobs(self):
        # The dmabuf (Linux) and IOSurface (macOS) copies were one GPU job each, the size of
        # the window, as the Windows one was before. They now go through one banded copy, each
        # band submitted and waited for before the next, with the same 2 Mpixel limit.
        unix = (RENDERER / "dsx_gfx_display_presenter.cpp").read_text(encoding="utf-8")
        macos = (RENDERER / "dsx_gfx_display.macos.cpp").read_text(encoding="utf-8")
        banded = unix[unix.index("bool copy_in_bands("):unix.index("bool present_dmabuf(")]
        self.assertIn("dsx::copy_bands(width, height);", banded)
        loop = banded[banded.index("for (size_t band = 0; band < bands.size(); ++band) {"):]
        self.assertLess(loop.index("vkQueueSubmit"), loop.index("finish_copy("))
        # Each band covers its own rows of the frame, in the copy and in the blit.
        self.assertIn("region.extent = {width, rows, 1};", banded)
        self.assertIn("region.srcOffset = {0, top, 0};", banded)
        self.assertIn("region.srcOffsets[0] = {0, top, 0};", banded)
        # The images are taken over in the first band and handed back in the last.
        self.assertLess(banded.index("if (first) {"), banded.index("if (last) {"))
        # Neither path submits a copy of its own any more.
        dmabuf = unix[unix.index("bool present_dmabuf("):unix.index("void present_pixels(")]
        self.assertNotIn("vkQueueSubmit", dmabuf)
        self.assertIn("copy_in_bands(*emu, presenter, display_id, source->image, slot.image", dmabuf)
        iosurface = macos[macos.index("bool present_iosurface("):macos.index("bool present_on_host(")]
        self.assertNotIn("vkQueueSubmit", iosurface)
        self.assertIn("copy_in_bands(*emu, presenter, display_id, source->image, target->image", iosurface)

    def test_pr3_renderer_on_macos_finds_moltenvk_without_being_told(self):
        # stream_renderer_init clears ANDROID_EMU_VK_ICD, and without portability enumeration
        # the loader hides MoltenVK: creating the instance failed with
        # VK_ERROR_INCOMPATIBLE_DRIVER on every Mac.
        for script in (FETCH_SCRIPT, RENDERER / "fetch.sh"):
            self.assertIn("0013", script.read_text(encoding="utf-8"))
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0013-use-moltenvk-when-the-host-vulkan-is-asked-for.patch").read_text(encoding="utf-8")
        self.assertIn('+        (vulkanIcd == "moltenvk") || (vulkanIcd.empty() && moltenVKSupported);', patch)
        self.assertIn('-    const bool moltenVKEnabled = (vulkanIcd == "moltenvk");', patch)

    def test_pr3_renderer_fails_rather_than_crashes_when_no_graphics_api_starts(self):
        # A guest that asks for Vulkan only gets no GL emulation, and when Vulkan then failed
        # the GL compositor was taken from the GL emulation that was never made (exit 139).
        for script in (FETCH_SCRIPT, RENDERER / "fetch.sh"):
            self.assertIn("0014", script.read_text(encoding="utf-8"))
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0014-fail-the-start-when-no-graphics-api-starts.patch").read_text(encoding="utf-8")
        self.assertIn("+    if (!fb->m_emulationVk && !fb->m_emulationGl) {", patch)
        self.assertIn("+        return false;", patch)

    def test_nfr5_renderer_survives_a_lost_device_and_a_bad_guest_command(self):
        # A GPU reset made every guest call end the window manager through on_DeviceLost, and
        # one guest's bad command did through the decoders' aborts.
        for script in (FETCH_SCRIPT, RENDERER / "fetch.sh"):
            self.assertIn("0015", script.read_text(encoding="utf-8"))
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0015-survive-a-lost-device-and-a-fatal-guest-error.patch").read_text(encoding="utf-8")
        self.assertIn("-        GFXSTREAM_ABORT(FatalError(VK_ERROR_DEVICE_LOST));", patch)
        self.assertIn("+    } catch (const emugl::GuestFatalError& error) {", patch)
        self.assertIn("+bool VkEmulation::remakeDeviceLocked() {", patch)
        self.assertNotIn("+            VK_CHECK(", patch)
        aemu = (HERE.parents[2] / "patches" / "aemu" /
                "0002-end-a-guest-stream-rather-than-the-host-on-a-fatal-error.patch").read_text(encoding="utf-8")
        self.assertIn("+        throw GuestFatalError(mOss.str());", aemu)
        self.assertIn('+    OutputLog(stderr, \'F\', mFile, mLine, 0, "%s", mOss.str().c_str());', aemu)

    def test_nfr5_every_guest_channel_has_an_event_callback_for_its_stop(self):
        # The render thread stops a guest's channel from the host after a fatal command, and
        # the channel calls its event callback on a stop: an empty one threw
        # std::bad_function_call out of the render thread and ended the process.
        backend = (RENDERER / "dsx_gfx_backend.cpp").read_text(encoding="utf-8")
        self.assertEqual(backend.count("createRenderChannel("), 1)
        self.assertIn("channel->setEventCallback(", backend)
        self.assertEqual(backend.count("create_channel(renderer)"), 2)

    def test_pr3_gpu_preference_names_clear_x11_macros(self):
        # X11/X.h, which EGL pulls in on Linux, defines None as a macro.
        patch = (HERE.parents[2] / "patches" / "gfxstream" /
                 "0007-select-the-gpu-the-embedder-asks-for.patch").read_text(encoding="utf-8")
        self.assertNotIn("Rule::None", patch)
        self.assertNotIn("Rule::None", (RENDERER / "dsx_gfx_backend.cpp").read_text(encoding="utf-8"))

    def test_nfr1_renderer_headers_name_no_x11_macro(self):
        # The renderer's own headers go into files that include X11/X.h on Linux, where
        # None is a macro: an enumerator called None stopped the Linux renderer's build.
        for header in sorted(INCLUDE.glob("*.h")):
            text = header.read_text(encoding="utf-8")
            code = "\n".join(line.split("//", 1)[0] for line in text.splitlines())
            self.assertNotRegex(code, r"\bNone\b", header.name)

    def test_nfr1_windows_build_prefers_visual_studios_clang(self):
        # Visual Studio's C++ library refuses a clang older than the one it ships with, so
        # a standalone LLVM earlier on PATH must not be the compiler.
        script = (RENDERER / "build.ps1").read_text(encoding="utf-8")
        self.assertIn('VC\\Tools\\Llvm\\$VsLlvmArch\\bin', script)
        self.assertLess(script.index("$VsClangBin;$env:PATH"),
                        script.index("$HasClangCl = "))


class LinkListTests(unittest.TestCase):
    """The renderer's link list (dsx_gfx_backend.link): one linker argument a line, every
    library and framework the archive's objects need, for the macOS the app declares."""

    def link_list(self, platform: str, items: list) -> list:
        cmake = shutil.which("cmake")
        if not cmake:
            self.skipTest("cmake is not installed")
        run = subprocess.run(
            [cmake, f"-DDSX_GFX_LINK_PLATFORM={platform}",
             "-DDSX_GFX_LINK_ITEMS=" + ";".join(items), "-P", str(RENDERER / "link_list.cmake")],
            capture_output=True, text=True, check=True)
        out = run.stdout + run.stderr
        body = out[out.index("LINK LIST BEGIN") + len("LINK LIST BEGIN"):out.index("LINK LIST END")]
        return [line for line in body.splitlines() if line]

    def test_pr3_an_item_naming_several_libraries_becomes_one_argument_each(self):
        # gfxstream's EGL translator links "-ldl -lpthread" as one item on Linux; one line of
        # it asked the linker for a library called "dl -lpthread".
        lines = self.link_list("linux", ["-ldl -lpthread", "-ldl", "rt", "-Wl,-Bsymbolic"])
        self.assertEqual(lines, ["-ldl", "-lpthread", "-lrt", "-Wl,-Bsymbolic", "-lstdc++", "-lm",
                                 "-lgcc", "-lc"])

    def test_pr3_the_linux_list_ends_with_the_c_library(self):
        # rustc names the C library before the archive and links with -nodefaultlibs. On ARM64
        # the archive's objects read __stack_chk_guard from the dynamic loader, which only the C
        # library's linker script brings in, and only after something asked for it.
        self.assertEqual(self.link_list("linux", ["dl"])[-4:],
                         ["-lstdc++", "-lm", "-lgcc", "-lc"])

    def test_pr3_each_framework_is_named_once_as_two_arguments(self):
        lines = self.link_list("macos", [
            "-framework Foundation", "-framework AppKit -framework IOKit",
            "-framework AppKit -framework QuartzCore -framework IOSurface",
            "-framework CoreFoundation", "-framework OpenGL"])
        frameworks = [lines[i + 1] for i, line in enumerate(lines) if line == "-framework"]
        self.assertEqual(frameworks, ["Foundation", "AppKit", "IOKit", "QuartzCore", "IOSurface",
                                      "CoreFoundation", "OpenGL"])
        self.assertEqual(lines[-2:], ["-lc++", "-lobjc"])
        for line in lines:
            self.assertFalse(line.startswith("-") and " " in line, line)

    def test_pr3_windows_libraries_keep_their_names(self):
        self.assertEqual(self.link_list("windows", ["d3d9", "Shlwapi.lib", "ws2_32"]),
                         ["d3d9.lib", "Shlwapi.lib", "ws2_32.lib"])

    def test_pr3_the_list_carries_every_framework_the_macos_objects_call(self):
        # gfxstream's MacNative.m and macTouchOpenGL.m call OpenGL and CGL, but its CMake names
        # only AppKit and IOSurface (its shared library left them to -undefined dynamic_lookup).
        cmake = CMAKE_FILE.read_text(encoding="utf-8")
        self.assertIn('"-framework CoreFoundation" "-framework OpenGL"', cmake)
        self.assertIn('include("${CMAKE_CURRENT_SOURCE_DIR}/link_list.cmake")', cmake)
        self.assertIn("dsx_gfx_link_arguments(DSX_GFX_SYSTEM_LIBRARIES)", cmake)

    def test_pr3_the_archive_and_dsa_gfx_are_built_for_the_macos_the_app_declares(self):
        cmake = CMAKE_FILE.read_text(encoding="utf-8")
        # Read before project(), which takes it, and written into the list.
        self.assertLess(cmake.index("LSMinimumSystemVersion"), cmake.index("project(host_gfxstream"))
        self.assertIn("# macos-deployment-target ${CMAKE_OSX_DEPLOYMENT_TARGET}", cmake)
        sys_dir = RENDERER / "sys"
        build = (sys_dir / "build.rs").read_text(encoding="utf-8")
        self.assertIn('"# macos-deployment-target "', build)
        self.assertIn("cargo:macos_deployment_target={target}", build)
        rule = (sys_dir / "link_renderer.rs").read_text(encoding="utf-8")
        self.assertIn("DEP_DSX_GFX_BACKEND_MACOS_DEPLOYMENT_TARGET", rule)
        self.assertIn("cargo:rustc-env=MACOSX_DEPLOYMENT_TARGET={target}", rule)

    def test_pr3_the_build_script_refuses_a_line_with_several_flags(self):
        build = (RENDERER / "sys" / "build.rs").read_text(encoding="utf-8")
        self.assertIn("line.starts_with('-') && line.contains(char::is_whitespace)", build)


if __name__ == "__main__":
    unittest.main()
