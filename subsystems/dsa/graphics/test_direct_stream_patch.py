"""Tests for host patch 0053: the render thread reads and answers its guest itself.

Each guest call the guest waits on (vkWaitForFences, vkGetFenceStatus, a memory query, a handle
it gets back) used to wake three renderer threads in turn: the embedder's reader, which queued
the bytes on the render channel, the render thread, and the embedder's reply thread, which took
the answer off the channel and sent it. The rule is dsx_direct_stream.h, tested in
tests/direct_stream_test.cpp; the round trips are timed on the build machine's Vulkan device by
host/test_host_renderer.py. These check that the renderer and the backend use it."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE.parents[2] / "patches" / "gfxstream").glob("0053-*.patch"))
HEADER = HERE.parents[2] / "dsx/hal/graphics/include" / "dsx_direct_stream.h"
BACKEND = HERE.parents[2] / "dsx/hal/graphics/renderer" / "dsx_gfx_backend.cpp"


def read(path):
    return path.read_text(encoding="utf-8")


def function(source, start):
    body = source[source.index(start):]
    return body[:body.index("\n}\n")]


def added(patch):
    return "\n".join(l[1:] for l in patch.splitlines()
                     if l.startswith("+") and not l.startswith("+++"))


class DirectStreamPatchTests(unittest.TestCase):
    def setUp(self):
        self.patch = read(PATCH)

    def test_pr3_the_patch_changes_only_the_channel_stream(self):
        files = re.findall(r"^diff --git a/(\S+) ", self.patch, flags=re.M)
        self.assertEqual(files, ["host/ChannelStream.cpp"])
        removed = [l for l in self.patch.splitlines()
                   if l.startswith("-") and not l.startswith("---")]
        self.assertEqual(removed, [], "a channel with no direct stream works as before")

    def test_pr3_the_render_thread_writes_its_answer_to_the_guest_itself(self):
        text = added(self.patch)
        self.assertIn('#include "dsx_direct_stream.h"', text)
        self.assertIn("static thread_local dsx::DirectStreamLookup tDirectStream;", text)
        self.assertIn("dsx::writeAll(*direct, mWriteBuffer.data(), size)", text)
        # The answer is not queued for another thread.
        self.assertNotIn("writeToGuest", text)

    def test_pr3_the_render_thread_reads_the_guest_into_its_own_buffer(self):
        text = added(self.patch)
        self.assertIn("count = dsx::readSome(*direct, dst, wanted);", text)
        # It waits only when nothing has come yet, as the channel read did.
        self.assertIn("if (count > 0) {\n                break;", text)
        # The end of the stream ends the channel, which wakes the serving thread.
        self.assertIn("mChannel->stopFromHost();\n                return nullptr;", text)

    def test_pr3_the_fetch_applies_0053_after_0052(self):
        self.assertIn(" 0052 0053", read(HERE.parents[2] / "dsx/hal/graphics/renderer" / "fetch.sh"))
        fetch = read(HERE.parents[2] / "dsx/hal/graphics/renderer" / "fetch.ps1")
        self.assertLess(fetch.index('"0052-*.patch"'), fetch.index('"0053-*.patch"'))


class ServeStreamTests(unittest.TestCase):
    def setUp(self):
        self.backend = read(BACKEND)
        # The one function both entry points serve a stream by, where there are two of them.
        own = "static int serve_guest_stream("
        self.serve = function(self.backend, own if own in self.backend else
                              "extern \"C\" DSX_GFX_EXPORT int dsx_gfx_serve_stream(")

    def test_pr3_no_thread_pumps_a_guest_stream(self):
        self.assertNotIn("std::thread", self.serve)
        self.assertNotIn("dsa-gfx-reply", self.backend)
        # The serving thread reads nothing from the guest itself.
        self.assertNotIn("read_cb(user_data", self.serve)

    def test_pr3_the_stream_is_registered_before_the_render_thread_is_woken(self):
        add = self.serve.index("dsx::directStreams().add(impl, &direct);")
        wake = self.serve.index("channel->tryWrite(gfxstream::RenderChannel::Buffer());")
        self.assertLess(add, wake)

    def test_nfr5_no_callback_is_called_after_the_stream_is_served(self):
        close = self.serve.index("write_cb(user_data, nullptr, 0);")
        finished = self.serve.index("impl->renderThread()->waitForFinished();")
        removed = self.serve.index("dsx::directStreams().remove(impl);")
        self.assertLess(close, finished)
        self.assertLess(finished, removed)

    def test_nfr3_the_serving_thread_sleeps_until_the_channel_stops(self):
        self.assertIn("channel->waitUntilReadable();", self.serve)
        self.assertNotIn("readBefore", self.serve)
        self.assertNotIn("sleep_for", self.serve)
        self.assertNotIn("Sleep(", self.serve)


class HeaderTests(unittest.TestCase):
    def test_pr3_the_render_thread_asks_until_it_finds_its_stream_then_no_more(self):
        header = read(HEADER)
        self.assertIn("if (!found_) found_ = streams.find(channel);", header)


if __name__ == "__main__":
    unittest.main()
