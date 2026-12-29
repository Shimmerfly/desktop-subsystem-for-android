"""Tests for a renderer that sleeps while the guest sends nothing.

With Android dozing and only unchanged widgets on the desktop, the renderer still woke about a
hundred and fifty times a second: each guest command stream's reply pump asked its channel for
an answer every 10 ms, each stream's read gave up every 50 ms to be asked again, and the trim
looked every second. Now the reply pump waits on its channel, the reads wait for the guest with
no time limit (the renderer ends a stream by writing nothing, which closes it), and the trim
sleeps until something can leave it work, looking a second later only while a look left
something waiting (dsx_trim_wake.h, tested in tests/trim_wake_test.cpp). Patch 0050 lets it ask
whether gfxstream still holds something for it."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE.parents[2] / "patches" / "gfxstream").glob("0050-*.patch"))
BACKEND = HERE.parents[2] / "dsx/hal/graphics/renderer" / "dsx_gfx_backend.cpp"
HEADER = HERE.parents[2] / "dsx/hal/graphics/renderer" / "dsx_gfx_backend.h"
MEMORY = HERE.parents[2] / "dsx/hal/graphics/renderer" / "dsx_gfx_memory.cpp"
DISPLAY = HERE.parents[2] / "dsx/hal/graphics/renderer" / "dsx_gfx_display.mingw.cpp"
SHARED = HERE.parents[2] / "dsx/hal/graphics/renderer" / "dsx_gfx_shared_memory.cpp"
WAKE = HERE.parents[2] / "dsx/hal/graphics/include" / "dsx_trim_wake.h"


def read(path):
    return path.read_text(encoding="utf-8")


def added(name):
    text = read(PATCH)
    for part in re.split(r"^diff --git ", text, flags=re.M):
        if part.startswith(f"a/{name} "):
            return "\n".join(l[1:] for l in part.splitlines()
                             if l.startswith("+") and not l.startswith("+++"))
    raise AssertionError(f"{PATCH.name} does not change {name}")


def function(source, start):
    body = source[source.index(start):]
    return body[:body.index("\n}\n")]


class TrimWakeTests(unittest.TestCase):
    def test_nfr3_the_patch_only_adds_two_questions(self):
        text = read(PATCH)
        files = re.findall(r"^diff --git a/(\S+) ", text, flags=re.M)
        self.assertEqual(files, ["host/FrameBuffer.cpp", "host/FrameBuffer.h",
                                 "host/vulkan/VkCommonOperations.cpp",
                                 "host/vulkan/VkCommonOperations.h"])
        removed = [l for l in text.splitlines() if l.startswith("-") and not l.startswith("---")]
        self.assertEqual(removed, [])
        self.assertIn("bool hasDelayedColorBuffers();", added("host/FrameBuffer.h"))
        delayed = added("host/FrameBuffer.cpp")
        self.assertIn("AutoLock colorBufferMapLock(m_colorBufferMapLock);", delayed)
        self.assertIn("return !m_colorBufferDelayedCloseList.empty();", delayed)
        self.assertIn("bool hasRetiredOrStaging();", added("host/vulkan/VkCommonOperations.h"))
        retired = added("host/vulkan/VkCommonOperations.cpp")
        self.assertIn("std::lock_guard<std::mutex> lock(mMutex);", retired)
        self.assertIn("!mRetired.empty()", retired)
        self.assertIn("mStaging.buffer != VK_NULL_HANDLE", retired)

    def test_pr3_every_context_line_starts_with_a_space(self):
        in_hunk = False
        for line in read(PATCH).splitlines():
            if line.startswith("@@"):
                in_hunk = True
            elif line.startswith("diff --git"):
                in_hunk = False
            elif in_hunk:
                self.assertTrue(line[:1] in (" ", "+", "-"), repr(line))

    def test_pr3_the_fetch_applies_0050_after_0049(self):
        self.assertIn(" 0049 0050", read(HERE.parents[2] / "dsx/hal/graphics/renderer" / "fetch.sh"))
        fetch = read(HERE.parents[2] / "dsx/hal/graphics/renderer" / "fetch.ps1")
        self.assertLess(fetch.index('"0049-*.patch"'), fetch.index('"0050-*.patch"'))

    def test_nfr3_the_serving_thread_waits_on_its_channel_with_no_time_limit(self):
        backend = read(BACKEND)
        # The one function both entry points serve a stream by, where there are two of them.
        own = "static int serve_guest_stream("
        serve = function(backend, own if own in backend else
                         "extern \"C\" DSX_GFX_EXPORT int dsx_gfx_serve_stream(")
        self.assertNotIn("readBefore", serve)
        self.assertNotIn("kWaitUs", serve)
        self.assertNotIn("getUnixTimeUs", serve)
        self.assertIn("channel->waitUntilReadable();", serve)
        # It ends a read waiting for the guest by closing the stream: a write of nothing.
        self.assertIn("write_cb(user_data, nullptr, 0);", serve)
        # The guest's commands may leave the trim work: each read of the render thread's wakes
        # it.
        reader = function(backend, "static int direct_stream_read(")
        self.assertIn("dsx_gfx_trim_work();", reader)
        header = read(HEADER)
        self.assertIn("A write of nothing with a null `buf` closes the stream", header)
        self.assertIn("Waits with no time limit until bytes", header)

    def test_nfr3_the_trim_sleeps_until_work_comes(self):
        memory = read(MEMORY)
        self.assertIn('#include "dsx_trim_wake.h"', memory)
        self.assertNotIn("kTrimInterval", memory)
        self.assertNotIn("wait_for(", memory)
        self.assertIn("s_trim_wake.run(trim_look);", memory)
        # The thread goes by the program's name and "-trim": dsa-gfx-trim in DSA.
        self.assertIn('std::string(dsx_gfx_program_name()) + "-trim";', memory)
        look = function(memory, "bool trim_look() {")
        for question in ("fb->hasDelayedColorBuffers()", "emu->hasRetiredOrStaging()",
                         "s_gone.pending()"):
            self.assertIn(question, look)
        # Shared graphics memory a guest file still holds waits for no time: the guest kernel's
        # note wakes the look that takes it back.
        self.assertIn("dsx::graphicsMemory().reclaim();", look)
        self.assertNotIn("heldBytes", look)
        # What can leave it work says so.
        self.assertIn("dsx_gfx_trim_work();",
                      function(memory, "VKAPI_ATTR void VKAPI_CALL counted_destroy_through_decoder("))
        self.assertIn("dsx_gfx_trim_work();",
                      function(memory, "void dsx_gfx_memory_process_ended(void) {"))
        self.assertIn("dsx_gfx_trim_work();", read(DISPLAY))
        self.assertIn("dsx_gfx_trim_work();", read(SHARED))
        wake = read(WAKE)
        self.assertIn("static constexpr std::chrono::milliseconds kInterval{1000};", wake)
        self.assertIn("trim_wake_test.cpp", read(HERE / "tests" / "test.sh"))

    def test_nfr3_a_revoke_of_shared_graphics_memory_wakes_the_trim(self):
        memory = read(MEMORY)
        install = function(memory, "void dsx_gfx_memory_install(")
        self.assertIn("dsx::graphicsMemory().setRevokeWake([] { dsx_gfx_trim_work(); });", install)
        uninstall = function(memory, "void dsx_gfx_memory_uninstall(void) {")
        self.assertLess(uninstall.index("setRevokeWake(nullptr);"), uninstall.index("stop_trim();"))

    def test_nfr3_the_guest_kernels_release_notes_wake_the_trim(self):
        pipe = function(read(BACKEND), "extern \"C\" DSX_GFX_EXPORT int dsx_gfx_process_pipe(")
        # Its connection is told apart by its first word, before a process's confirm is checked.
        self.assertLess(pipe.index("confirm == dsx::kReleaseNotesHello"), pipe.index("confirm != 100"))
        notes = pipe[pipe.index("confirm == dsx::kReleaseNotesHello"):pipe.index("confirm != 100")]
        self.assertIn("note == dsx::kReleasedNote", notes)
        self.assertIn("dsx_gfx_trim_work();", notes)
        # It is no process: no puid, no registration, nothing written back.
        self.assertNotIn("puid", notes)
        self.assertNotIn("write_cb", notes)
        header = read(HERE.parents[2] / "dsx/hal/graphics/include" / "dsx_graphics_memory.h")
        self.assertIn("inline constexpr int32_t kReleaseNotesHello = 101;", header)
        self.assertIn("inline constexpr uint32_t kReleasedNote = 0x31525344;  // \"DSR1\"", header)


if __name__ == "__main__":
    unittest.main()
