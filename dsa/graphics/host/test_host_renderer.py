"""Smoke test for gfxstream host renderer initialized on software Vulkan."""

import ctypes
import json
import os
import socket
import statistics
import struct
import subprocess
import sys
import threading
import time
import unittest
from pathlib import Path

DSA_GFX_GPU_LUID = 1
DSA_GFX_GPU_NAME = 4


class GpuInfo(ctypes.Structure):
    _fields_ = [
        ("name", ctypes.c_char * 256),
        ("device_type", ctypes.c_uint32),
        ("luid", ctypes.c_uint8 * 8),
        ("luid_valid", ctypes.c_int32),
        ("preference_matched", ctypes.c_int32),
    ]


def probe_gpu_selection(dll_path, rule, argument):
    """Asks the backend for a GPU, starts it, and prints what it chose as JSON.

    Runs in a process of its own, because the renderer starts once per process."""
    if hasattr(os, "add_dll_directory"):
        os.add_dll_directory(str(Path(dll_path).parent))
    lib = ctypes.CDLL(dll_path)
    lib.dsa_gfx_select_gpu.argtypes = [ctypes.c_uint32, ctypes.c_void_p, ctypes.c_char_p]
    lib.dsa_gfx_select_gpu.restype = ctypes.c_int
    lib.dsa_gfx_init.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
    lib.dsa_gfx_init.restype = ctypes.c_int
    lib.dsa_gfx_get_gpu_info.argtypes = [ctypes.POINTER(GpuInfo)]
    lib.dsa_gfx_get_gpu_info.restype = ctypes.c_int
    lib.dsa_gfx_teardown.argtypes = []
    lib.dsa_gfx_teardown.restype = None

    luid = (ctypes.c_uint8 * 8)(*bytes.fromhex(argument)) if rule == DSA_GFX_GPU_LUID else None
    name = argument.encode() if rule == DSA_GFX_GPU_NAME else None
    result = {"select": lib.dsa_gfx_select_gpu(rule, luid and ctypes.addressof(luid), name)}
    result["init"] = lib.dsa_gfx_init(256, 256)
    info = GpuInfo()
    result["info"] = lib.dsa_gfx_get_gpu_info(ctypes.byref(info))
    result["name"] = info.name.decode(errors="replace")
    result["matched"] = info.preference_matched
    # Too late: the renderer has already chosen.
    result["select_after_init"] = lib.dsa_gfx_select_gpu(DSA_GFX_GPU_NAME, None, b"x")
    lib.dsa_gfx_teardown()
    print(json.dumps(result))


class StreamRendererParam(ctypes.Structure):
    _fields_ = [
        ("key", ctypes.c_uint64),
        ("value", ctypes.c_uint64),
    ]


class StreamRendererResourceCreateArgs(ctypes.Structure):
    _fields_ = [
        ("handle", ctypes.c_uint32),
        ("target", ctypes.c_uint32),
        ("format", ctypes.c_uint32),
        ("bind", ctypes.c_uint32),
        ("width", ctypes.c_uint32),
        ("height", ctypes.c_uint32),
        ("depth", ctypes.c_uint32),
        ("array_size", ctypes.c_uint32),
        ("last_level", ctypes.c_uint32),
        ("nr_samples", ctypes.c_uint32),
        ("flags", ctypes.c_uint32),
    ]


FENCE_CALLBACK_TYPE = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.c_void_p)

STREAM_RENDERER_PARAM_USER_DATA = 1
STREAM_RENDERER_PARAM_RENDERER_FLAGS = 2
STREAM_RENDERER_PARAM_FENCE_CALLBACK = 3
STREAM_RENDERER_PARAM_WIN0_WIDTH = 4
STREAM_RENDERER_PARAM_WIN0_HEIGHT = 5

STREAM_RENDERER_FLAGS_USE_SURFACELESS_BIT = 1 << 3
STREAM_RENDERER_FLAGS_USE_VK_BIT = 1 << 5

PIPE_TEXTURE_2D = 2
VIRGL_FORMAT_R8G8B8A8_UNORM = 67
VIRGL_BIND_SAMPLER_VIEW = 1 << 3
VIRGL_BIND_SCANOUT = 1 << 18
VIRGL_BIND_SHARED = 1 << 20


@FENCE_CALLBACK_TYPE
def dummy_fence_callback(user_data, fence_ptr):
    pass


class HostRendererSmokeTests(unittest.TestCase):
    def test_pr3_host_renderer_starts_on_vulkan(self):
        env_path = os.environ.get("GFXSTREAM_BACKEND_PATH")
        if not env_path or not Path(env_path).exists():
            self.skipTest("GFXSTREAM_BACKEND_PATH is not set or library does not exist.")

        dll_path = Path(env_path).resolve()
        if hasattr(os, "add_dll_directory"):
            os.add_dll_directory(str(dll_path.parent))

        lib = ctypes.CDLL(str(dll_path))

        lib.stream_renderer_init.argtypes = [
            ctypes.POINTER(StreamRendererParam),
            ctypes.c_uint64,
        ]
        lib.stream_renderer_init.restype = ctypes.c_int

        lib.stream_renderer_teardown.argtypes = []
        lib.stream_renderer_teardown.restype = None

        lib.stream_renderer_resource_create.argtypes = [
            ctypes.POINTER(StreamRendererResourceCreateArgs),
            ctypes.c_void_p,
            ctypes.c_uint32,
        ]
        lib.stream_renderer_resource_create.restype = ctypes.c_int

        lib.stream_renderer_resource_unref.argtypes = [ctypes.c_uint32]
        lib.stream_renderer_resource_unref.restype = None

        cookie = ctypes.c_uint64(0x1234)
        flags = STREAM_RENDERER_FLAGS_USE_VK_BIT | STREAM_RENDERER_FLAGS_USE_SURFACELESS_BIT

        params_list = [
            StreamRendererParam(STREAM_RENDERER_PARAM_USER_DATA, ctypes.addressof(cookie)),
            StreamRendererParam(
                STREAM_RENDERER_PARAM_FENCE_CALLBACK,
                ctypes.cast(dummy_fence_callback, ctypes.c_void_p).value,
            ),
            StreamRendererParam(STREAM_RENDERER_PARAM_RENDERER_FLAGS, flags),
            StreamRendererParam(STREAM_RENDERER_PARAM_WIN0_WIDTH, 256),
            StreamRendererParam(STREAM_RENDERER_PARAM_WIN0_HEIGHT, 256),
        ]
        params_array = (StreamRendererParam * len(params_list))(*params_list)

        init_ret = lib.stream_renderer_init(params_array, len(params_list))
        self.assertEqual(init_ret, 0, f"stream_renderer_init returned non-zero code {init_ret}")

        try:
            create_args = StreamRendererResourceCreateArgs(
                handle=1,
                target=PIPE_TEXTURE_2D,
                format=VIRGL_FORMAT_R8G8B8A8_UNORM,
                bind=VIRGL_BIND_SAMPLER_VIEW | VIRGL_BIND_SCANOUT | VIRGL_BIND_SHARED,
                width=256,
                height=256,
                depth=1,
                array_size=1,
                last_level=0,
                nr_samples=0,
                flags=0,
            )
            create_ret = lib.stream_renderer_resource_create(
                ctypes.byref(create_args), None, 0
            )
            self.assertEqual(
                create_ret,
                0,
                f"stream_renderer_resource_create failed with code {create_ret}",
            )

            lib.stream_renderer_resource_unref(1)
        finally:
            lib.stream_renderer_teardown()


def probe_init_without_vulkan(dll_path):
    """Starts the renderer on Vulkan in a process that has no Vulkan driver, and prints what
    stream_renderer_init returned. Runs in a process of its own, so that a crash shows up as
    the process dying rather than taking the test runner with it."""
    if hasattr(os, "add_dll_directory"):
        os.add_dll_directory(str(Path(dll_path).parent))
    lib = ctypes.CDLL(dll_path)
    lib.stream_renderer_init.argtypes = [ctypes.POINTER(StreamRendererParam), ctypes.c_uint64]
    lib.stream_renderer_init.restype = ctypes.c_int
    lib.stream_renderer_teardown.argtypes = []
    lib.stream_renderer_teardown.restype = None
    cookie = ctypes.c_uint64(0x1234)
    flags = STREAM_RENDERER_FLAGS_USE_VK_BIT | STREAM_RENDERER_FLAGS_USE_SURFACELESS_BIT
    params_list = [
        StreamRendererParam(STREAM_RENDERER_PARAM_USER_DATA, ctypes.addressof(cookie)),
        StreamRendererParam(
            STREAM_RENDERER_PARAM_FENCE_CALLBACK,
            ctypes.cast(dummy_fence_callback, ctypes.c_void_p).value,
        ),
        StreamRendererParam(STREAM_RENDERER_PARAM_RENDERER_FLAGS, flags),
        StreamRendererParam(STREAM_RENDERER_PARAM_WIN0_WIDTH, 256),
        StreamRendererParam(STREAM_RENDERER_PARAM_WIN0_HEIGHT, 256),
    ]
    params_array = (StreamRendererParam * len(params_list))(*params_list)
    result = lib.stream_renderer_init(params_array, len(params_list))
    if result == 0:
        lib.stream_renderer_teardown()
    print(json.dumps({"init": result}))


class MemoryStats(ctypes.Structure):
    _fields_ = [
        ("device_local_bytes", ctypes.c_uint64),
        ("host_visible_bytes", ctypes.c_uint64),
        ("imported_bytes", ctypes.c_uint64),
        ("largest_bytes", ctypes.c_uint64),
        ("device_local_count", ctypes.c_uint32),
        ("host_visible_count", ctypes.c_uint32),
        ("imported_count", ctypes.c_uint32),
        ("guest_processes", ctypes.c_int32),
    ]


class MemoryOwners(ctypes.Structure):
    _fields_ = [
        ("renderer_bytes", ctypes.c_uint64 * 3),
        ("guest_bytes", ctypes.c_uint64 * 3),
        ("largest_guest_device_bytes", ctypes.c_uint64 * 4),
        ("renderer_count", ctypes.c_uint32 * 3),
        ("guest_count", ctypes.c_uint32 * 3),
        ("guest_devices", ctypes.c_uint32),
        ("reserved", ctypes.c_uint32),
    ]


def probe_memory_stats(dll_path):
    """Starts the renderer, reads its memory accounting, and prints it as JSON. Runs in a
    process of its own, because the renderer starts once per process."""
    if hasattr(os, "add_dll_directory"):
        os.add_dll_directory(str(Path(dll_path).parent))
    lib = ctypes.CDLL(dll_path)
    lib.dsa_gfx_init.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
    lib.dsa_gfx_init.restype = ctypes.c_int
    lib.dsa_gfx_get_memory_stats.argtypes = [ctypes.POINTER(MemoryStats)]
    lib.dsa_gfx_get_memory_stats.restype = ctypes.c_int
    lib.dsa_gfx_get_memory_owners.argtypes = [ctypes.POINTER(MemoryOwners)]
    lib.dsa_gfx_get_memory_owners.restype = ctypes.c_int
    lib.dsa_gfx_teardown.argtypes = []
    lib.dsa_gfx_teardown.restype = None
    before = lib.dsa_gfx_get_memory_stats(ctypes.byref(MemoryStats()))
    owners_before = lib.dsa_gfx_get_memory_owners(ctypes.byref(MemoryOwners()))
    init = lib.dsa_gfx_init(256, 256)
    stats = MemoryStats()
    running = lib.dsa_gfx_get_memory_stats(ctypes.byref(stats))
    owners = MemoryOwners()
    owners_running = lib.dsa_gfx_get_memory_owners(ctypes.byref(owners))
    lib.dsa_gfx_teardown()
    after = lib.dsa_gfx_get_memory_stats(ctypes.byref(MemoryStats()))
    owners_after = lib.dsa_gfx_get_memory_owners(ctypes.byref(MemoryOwners()))
    counted = [stats.device_local_bytes, stats.host_visible_bytes, stats.imported_bytes]
    by_owner = [owners.renderer_bytes[k] + owners.guest_bytes[k] for k in range(3)]
    print(json.dumps({
        "init": init,
        "before": before,
        "running": running,
        "after": after,
        "processes": stats.guest_processes,
        "owners": [owners_before, owners_running, owners_after],
        "owners_add_up": counted == by_owner,
        "guest_devices": owners.guest_devices,
    }))


class RendererMemoryTests(unittest.TestCase):
    def test_nfr2_the_renderer_reports_its_memory_only_while_it_runs(self):
        env_path = os.environ.get("GFXSTREAM_BACKEND_PATH")
        if not env_path or not Path(env_path).exists():
            self.skipTest("GFXSTREAM_BACKEND_PATH is not set or library does not exist.")
        completed = subprocess.run(
            [sys.executable, __file__, "--probe-memory", str(Path(env_path).resolve())],
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        result = json.loads(completed.stdout.strip().splitlines()[-1])
        self.assertEqual(result["init"], 0, result)
        self.assertEqual(result["before"], -1, result)
        self.assertEqual(result["running"], 0, result)
        self.assertEqual(result["after"], -1, result)
        self.assertEqual(result["processes"], 0, result)
        # nfr1: the same memory by owner. With no guest connected, all of it is the renderer's
        # own device's, and the owners add up to the kinds.
        self.assertEqual(result["owners"], [-1, 0, -1], result)
        self.assertTrue(result["owners_add_up"], result)
        self.assertEqual(result["guest_devices"], 0, result)


class RendererWithoutVulkanTests(unittest.TestCase):
    def test_pr3_renderer_survives_a_host_without_a_vulkan_driver(self):
        env_path = os.environ.get("GFXSTREAM_BACKEND_PATH")
        if not env_path or not Path(env_path).exists():
            self.skipTest("GFXSTREAM_BACKEND_PATH is not set or library does not exist.")
        env = dict(os.environ)
        # The loader finds no driver: the one manifest it is pointed at does not exist.
        missing = str(Path(env_path).resolve().parent / "no-such-vulkan-driver.json")
        env["VK_ICD_FILENAMES"] = missing
        env["VK_DRIVER_FILES"] = missing
        env.pop("ANDROID_EMU_VK_ICD", None)
        done = subprocess.run(
            [sys.executable, __file__, "--probe-init-without-vulkan",
             str(Path(env_path).resolve())],
            capture_output=True,
            text=True,
            timeout=300,
            env=env,
        )
        # Starting may fail, but with an answer, not a crash.
        self.assertGreaterEqual(
            done.returncode, 0, f"the renderer died with signal {-done.returncode}:\n{done.stderr}"
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        result = json.loads(done.stdout.strip().splitlines()[-1])
        self.assertIsInstance(result["init"], int)


class RenderGpuSelectionTests(unittest.TestCase):
    def run_probe(self, rule, argument):
        env_path = os.environ.get("GFXSTREAM_BACKEND_PATH")
        if not env_path or not Path(env_path).exists():
            self.skipTest("GFXSTREAM_BACKEND_PATH is not set or library does not exist.")
        done = subprocess.run(
            [sys.executable, __file__, "--probe-gpu", str(Path(env_path).resolve()), str(rule), argument],
            capture_output=True,
            text=True,
            timeout=300,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        result = json.loads(done.stdout.strip().splitlines()[-1])
        self.assertEqual(result["select"], 0)
        self.assertEqual(result["init"], 0)
        self.assertEqual(result["info"], 0)
        self.assertEqual(result["select_after_init"], -1)
        return result

    # The one GPU the runner has: Lavapipe's Vulkan device is called "llvmpipe (LLVM ...)",
    # and on a Mac runner MoltenVK shows "Apple Paravirtual device".
    gpu_name = os.environ.get("DSA_TEST_GPU_NAME", "llvmpipe").lower()

    def test_pr3_renderer_runs_on_the_gpu_asked_for(self):
        # Asked in another case, so the match is not case sensitive.
        result = self.run_probe(DSA_GFX_GPU_NAME, self.gpu_name.upper())
        self.assertEqual(result["matched"], 1)
        self.assertIn(self.gpu_name, result["name"].lower())

    def test_pr3_renderer_ranks_the_gpus_when_none_matches(self):
        # No GPU has this LUID, so the renderer ranks them and says it did.
        result = self.run_probe(DSA_GFX_GPU_LUID, "ffffffffffffff7f")
        self.assertEqual(result["matched"], 0)
        self.assertIn(self.gpu_name, result["name"].lower())


# The render control calls the round trip probe makes, as the guest's encoder writes them.
OP_RC_GET_RENDERER_VERSION = 10000
OP_RC_CREATE_COLOR_BUFFER = 10012
OP_RC_CLOSE_COLOR_BUFFER = 10014
OP_RC_READ_COLOR_BUFFER = 10023
OP_RC_UPDATE_COLOR_BUFFER = 10024
GL_RGBA = 0x1908
GL_UNSIGNED_BYTE = 0x1401

STREAM_READ_FN = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t)
STREAM_WRITE_FN = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t)


def receive_exactly(sock, size):
    data = bytearray()
    while len(data) < size:
        chunk = sock.recv(size - len(data))
        if not chunk:
            raise ConnectionError("the renderer closed the stream")
        data.extend(chunk)
    return bytes(data)


def summary_us(samples):
    ordered = sorted(samples)
    return {
        "median_us": round(statistics.median(ordered) * 1e6, 1),
        "p95_us": round(ordered[int(len(ordered) * 0.95) - 1] * 1e6, 1),
    }


def probe_round_trips(dll_path):
    """Serves one guest stream on the renderer over a socket pair, as the window manager serves
    a guest's, and times what a compute app's frame waits on: a call it waits for an answer to,
    an upload of a 4 MiB picture and its read back. Prints the times and which renderer threads
    touched the stream as JSON. Runs in a process of its own, because the renderer starts once
    per process."""
    if hasattr(os, "add_dll_directory"):
        os.add_dll_directory(str(Path(dll_path).parent))
    lib = ctypes.CDLL(dll_path)
    lib.dsa_gfx_init.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
    lib.dsa_gfx_init.restype = ctypes.c_int
    lib.dsa_gfx_serve_stream.argtypes = [STREAM_READ_FN, STREAM_WRITE_FN, ctypes.c_void_p]
    lib.dsa_gfx_serve_stream.restype = ctypes.c_int
    lib.dsa_gfx_teardown.argtypes = []
    lib.dsa_gfx_teardown.restype = None

    init = lib.dsa_gfx_init(256, 256)
    if init != 0:
        print(json.dumps({"init": init}))
        return

    host, guest = socket.socketpair()
    readers = set()
    writers = set()
    closed = threading.Event()

    @STREAM_READ_FN
    def read_cb(_user, buf, count):
        readers.add(threading.get_native_id())
        try:
            view = (ctypes.c_char * count).from_address(buf)
            n = host.recv_into(memoryview(view).cast("B"), count)
        except OSError:
            return -1
        return n if n > 0 else -1

    @STREAM_WRITE_FN
    def write_cb(_user, buf, count):
        if not buf and count == 0:
            closed.set()
            try:
                host.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            return 0
        writers.add(threading.get_native_id())
        try:
            host.sendall(ctypes.string_at(buf, count))
        except OSError:
            return -1
        return count

    served = {}

    def serve():
        served["thread"] = threading.get_native_id()
        served["result"] = lib.dsa_gfx_serve_stream(read_cb, write_cb, None)

    server = threading.Thread(target=serve)
    server.start()

    result = {"init": init}
    try:
        guest.sendall(struct.pack("<I", 0))  # the client flags a guest connection starts with

        calls = []
        version = None
        for _ in range(2000):
            started = time.perf_counter()
            guest.sendall(struct.pack("<II", OP_RC_GET_RENDERER_VERSION, 8))
            version = struct.unpack("<i", receive_exactly(guest, 4))[0]
            calls.append(time.perf_counter() - started)
        result["version"] = version
        result["call"] = summary_us(calls[100:])

        width = height = 1024
        size = width * height * 4
        guest.sendall(struct.pack("<IIIII", OP_RC_CREATE_COLOR_BUFFER, 20, width, height, GL_RGBA))
        handle = struct.unpack("<I", receive_exactly(guest, 4))[0]
        result["color_buffer"] = handle

        picture = bytes((i * 7) & 0xFF for i in range(256)) * (size // 256)
        uploads = []
        readbacks = []
        same = True
        for _ in range(20):
            started = time.perf_counter()
            guest.sendall(struct.pack("<IIIiiiiIII", OP_RC_UPDATE_COLOR_BUFFER, 40 + size, handle,
                                      0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, size))
            guest.sendall(picture)
            receive_exactly(guest, 4)
            uploads.append(time.perf_counter() - started)

            started = time.perf_counter()
            guest.sendall(struct.pack("<IIIiiiiIII", OP_RC_READ_COLOR_BUFFER, 40, handle,
                                      0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, size))
            back = receive_exactly(guest, size)
            readbacks.append(time.perf_counter() - started)
            same = same and back == picture
        result["upload"] = summary_us(uploads[2:])
        result["upload_mb_s"] = round(size / statistics.median(uploads[2:]) / 1e6, 1)
        result["readback"] = summary_us(readbacks[2:])
        result["readback_mb_s"] = round(size / statistics.median(readbacks[2:]) / 1e6, 1)
        result["read_back_what_was_uploaded"] = same
        guest.sendall(struct.pack("<III", OP_RC_CLOSE_COLOR_BUFFER, 12, handle))
    finally:
        guest.close()
        server.join(timeout=60)
        lib.dsa_gfx_teardown()

    result["served"] = served.get("result")
    result["serving_thread"] = served.get("thread")
    result["reader_threads"] = sorted(readers)
    result["writer_threads"] = sorted(writers)
    result["closed_by_renderer"] = closed.is_set()
    print(json.dumps(result))


class RoundTripTests(unittest.TestCase):
    """What a guest app waits on goes through one renderer thread, and how long it takes on the
    build machine's Vulkan device. The times are printed for the record; they include this
    test's Python callbacks, so they are an upper bound of the renderer's own share."""

    def test_pr3_a_call_the_guest_waits_on_wakes_one_renderer_thread(self):
        env_path = os.environ.get("GFXSTREAM_BACKEND_PATH")
        if not env_path or not Path(env_path).exists():
            self.skipTest("GFXSTREAM_BACKEND_PATH is not set or library does not exist.")
        done = subprocess.run(
            [sys.executable, __file__, "--probe-round-trips", str(Path(env_path).resolve())],
            capture_output=True,
            text=True,
            timeout=300,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        result = json.loads(done.stdout.strip().splitlines()[-1])
        print("round trips through the renderer: " + json.dumps(result), file=sys.stderr)
        self.assertEqual(result["init"], 0, result)
        self.assertEqual(result["version"], 1, result)
        self.assertNotEqual(result["color_buffer"], 0, result)
        self.assertTrue(result["read_back_what_was_uploaded"], result)
        self.assertEqual(result["served"], 0, result)
        # The render thread reads the guest and writes its answers itself: one thread, not the
        # one that serves the stream, and no second thread that takes the answers from it.
        self.assertEqual(len(result["reader_threads"]), 1, result)
        self.assertEqual(result["writer_threads"], result["reader_threads"], result)
        self.assertNotIn(result["serving_thread"], result["reader_threads"], result)


if __name__ == "__main__":
    if len(sys.argv) == 5 and sys.argv[1] == "--probe-gpu":
        probe_gpu_selection(sys.argv[2], int(sys.argv[3]), sys.argv[4])
    elif len(sys.argv) == 3 and sys.argv[1] == "--probe-memory":
        probe_memory_stats(sys.argv[2])
    elif len(sys.argv) == 3 and sys.argv[1] == "--probe-init-without-vulkan":
        probe_init_without_vulkan(sys.argv[2])
    elif len(sys.argv) == 3 and sys.argv[1] == "--probe-round-trips":
        probe_round_trips(sys.argv[2])
    else:
        unittest.main()
