"""Tests for asking the host for the properties of every format at once.

OpenGL ES over Vulkan asks for most formats in every process before its first frame, each with a way to the
host and back. The guest driver's patch 0035 sends the questions for all of Vulkan 1.0's formats together,
reads the answers together, and keeps them with the physical device."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE.parents[2] / "patches/mesa/guest").glob("0035-*.patch"))
FOLDER = "src/gfxstream/guest/vulkan_enc/"


def added(name):
    for part in re.split(r"^diff --git ", PATCH.read_text(encoding="utf-8"), flags=re.M):
        if part.startswith(f"a/{FOLDER}{name} "):
            return "\n".join(line[1:] for line in part.splitlines()
                             if line.startswith("+") and not line.startswith("+++"))
    raise AssertionError(f"{PATCH.name} does not change {name}")


class FormatQuestionsPatchTests(unittest.TestCase):
    def test_nfr4_every_question_is_sent_before_an_answer_is_read(self):
        code = added("VkEncoder.cpp.inl")
        self.assertEqual(code.count("stream->read("), 1)
        loop = code[code.index("for (uint32_t format"):]
        self.assertLess(loop.index("\n    }"), loop.index("stream->read("))

    def test_nfr4_a_question_is_the_packet_the_host_knows(self):
        code = added("VkEncoder.cpp.inl")
        self.assertIn("OP_vkGetPhysicalDeviceFormatProperties", code)
        self.assertIn("4 + 4 + (sequenced ? 4 : 0) + 8 + 4 + sizeof(VkFormatProperties)", code)
        order = [code.index(f"put(&{name}, {length});") for name, length in
                 (("opcode", 4), ("size", 4), ("seqno", 4), ("device", 8), ("format", 4))]
        self.assertEqual(order, sorted(order))

    def test_nfr5_the_answers_of_an_ended_stream_are_not_kept(self):
        self.assertIn("const bool answered = !stream->isLost();", added("VkEncoder.cpp.inl"))
        code = added("func_table.cpp")
        asked = code.index("vkEnc->getFormatProperties(")
        self.assertLess(asked, code.index("__atomic_store_n(known, true, __ATOMIC_RELEASE);"))
        # Kept with the physical device: another renderer, on another GPU, has other answers.
        self.assertIn("gfxstream_physicalDevice->format_properties[index]", code)

    def test_nfr4_a_format_of_an_extension_is_still_asked_for_alone(self):
        self.assertIn("if (index < VK_FORMAT_ASTC_12x12_SRGB_BLOCK) {", added("func_table.cpp"))


if __name__ == "__main__":
    unittest.main()
