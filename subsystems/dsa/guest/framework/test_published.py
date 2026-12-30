"""Tests for published.py, which holds a library the framework build made against the published
build's own."""

import hashlib
import io
import struct
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import framework_lock  # noqa: E402
import published  # noqa: E402

NAME = framework_lock.PUBLISHED_OUTPUTS[0]


def library(exported=("a", "b"), needed=("libc.so",), name="libinputflinger.so", imported=("open",), size=4096):
    """A 64-bit shared library with only what other files see of it."""
    strings = b"\0"
    at = {}
    for text in (*exported, *imported, *needed, name):
        at[text] = len(strings)
        strings += text.encode() + b"\0"
    symbols = bytes(24)
    for symbol in imported:
        symbols += struct.pack("<IBBHQQ", at[symbol], 0x12, 0, 0, 0, 0)
    for symbol in exported:
        symbols += struct.pack("<IBBHQQ", at[symbol], 0x12, 0, 7, 0x1000, 4)
    dynamic = b"".join(struct.pack("<QQ", 1, at[n]) for n in needed)
    dynamic += struct.pack("<QQ", 14, at[name]) + bytes(16)
    body = strings + symbols + dynamic
    offsets = [64, 64 + len(strings), 64 + len(strings) + len(symbols)]
    sections = bytes(64)
    for kind, offset, length, link, entry in ((3, offsets[0], len(strings), 0, 0), (11, offsets[1], len(symbols), 1, 24),
                                              (6, offsets[2], len(dynamic), 1, 16)):
        sections += struct.pack("<IIQQQQIIQQ", 0, kind, 0, 0, offset, length, link, 0, 8, entry)
    header = bytearray(64)
    header[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<Q", header, 0x28, 64 + len(body))
    struct.pack_into("<HH", header, 0x3A, 64, 4)
    return (bytes(header) + body + sections).ljust(size, b"\0")


class DifferenceTests(unittest.TestCase):
    def test_fr5_the_same_library_has_no_problem(self):
        self.assertEqual(published.differences(library(), library())[0], [])

    def test_fr5_a_symbol_that_is_gone_is_a_problem(self):
        problems, _ = published.differences(library(), library(exported=("a",)))
        self.assertEqual(len(problems), 1)
        self.assertIn("1 symbols the published library exports are gone: b", problems[0])

    def test_fr5_a_symbol_it_only_imports_does_not_stand_for_an_exported_one(self):
        problems, _ = published.differences(library(), library(exported=("a",), imported=("open", "b")))
        self.assertEqual(len(problems), 1)

    def test_fr5_a_new_symbol_is_told_and_is_no_problem(self):
        problems, notes = published.differences(library(), library(exported=("a", "b", "c")))
        self.assertEqual(problems, [])
        self.assertIn("new symbols: c", notes)

    def test_fr5_other_needed_libraries_are_a_problem(self):
        problems, _ = published.differences(library(), library(needed=("libc.so", "libnew.so")))
        self.assertIn("libnew.so added, none gone", problems[0])

    def test_fr5_another_size_than_one_change_makes_is_a_problem(self):
        self.assertEqual(published.differences(library(size=100000), library(size=101000))[0], [])
        self.assertEqual(len(published.differences(library(size=100000), library(size=90000))[0]), 1)

    def test_fr5_a_rust_symbol_is_the_same_whatever_its_crates_hash(self):
        self.assertEqual(published.differences(library(exported=("_RNvCsabc_4main",)),
                                               library(exported=("_RNvCsxyz_4main",)))[0], [])

    def test_fr5_a_file_that_is_no_library_is_a_problem(self):
        self.assertEqual(len(published.differences(library(), b"nothing")[0]), 1)


class Answer(io.BytesIO):
    def __init__(self, data, headers, url):
        super().__init__(data)
        self.headers, self.url = headers, url

    def geturl(self):
        return self.url


class FetchTests(unittest.TestCase):
    def test_fr5_only_the_archives_directory_and_the_library_are_fetched(self):
        archive = io.BytesIO()
        with zipfile.ZipFile(archive, "w") as z:
            z.writestr("OTHER", bytes(8 << 20))
            z.writestr("NAME", b"the library")
        data = archive.getvalue()
        sent = []

        def serve(request):
            first, last = (int(n) for n in request.get_header("Range")[len("bytes="):].split("-"))
            part = data[first:last + 1]
            sent.append(len(part))
            return Answer(part, {"Content-Range": f"bytes {first}-{last}/{len(data)}"}, request.full_url)

        with zipfile.ZipFile(io.BufferedReader(published.RangeFile("https://example.test/a.zip", serve), 1 << 16)) as z:
            self.assertEqual(z.read("NAME"), b"the library")
        self.assertLess(sum(sent), 1 << 20)

    def test_fr5_each_processors_library_is_of_its_own_image(self):
        images = [{"android_major": 17, "arch": "x86_64", "target": "x"}, {"android_major": 17, "arch": "arm64", "target": "a"}]
        self.assertEqual(published.image_of(images, 17, "arm64")["target"], "a")
        with self.assertRaises(published.PublishedError):
            published.image_of(images, 16, "arm64")


class CheckTests(unittest.TestCase):
    def check(self, ours, theirs, pinned=None):
        # The others are as published.
        same = library()
        files = {name: (same, same, same) for name in framework_lock.PUBLISHED_OUTPUTS}
        files[NAME] = (ours, theirs, pinned or theirs)
        version = {"published": {"arm64": {name: hashlib.sha256(pin).hexdigest() for name, (_, _, pin) in files.items()}}}
        with tempfile.TemporaryDirectory() as tmp:
            for name, (built, _, _) in files.items():
                (Path(tmp) / name).parent.mkdir(parents=True, exist_ok=True)
                (Path(tmp) / name).write_bytes(built)
            return published.check(version, "arm64", tmp, {name: of for name, (_, of, _) in files.items()})

    def test_fr5_the_collected_library_is_held_against_the_pinned_one(self):
        self.assertEqual(self.check(library(), library()), [])
        self.assertEqual(len(self.check(library(exported=("a",)), library())), 1)

    def test_fr5_another_file_than_the_pinned_one_is_refused(self):
        self.assertIn("not the one the lock pins", self.check(library(), library(), pinned=b"other")[0])

    def test_fr5_the_lock_pins_every_release_and_processor(self):
        lock = framework_lock.load()
        pins = [version["published"][arch][NAME] for version in lock["versions"] for arch in framework_lock.ARCHES]
        self.assertEqual(len(set(pins)), 2 * len(lock["versions"]))
        del lock["versions"][0]["published"]["arm64"]
        with self.assertRaisesRegex(framework_lock.LockError, "libinputflinger.so for arm64"):
            framework_lock.check(lock)

    def test_fr5_the_build_compares_before_it_keeps_the_files(self):
        workflow = (HERE.parents[3] / ".github/workflows/framework.yml").read_text(encoding="utf-8")
        steps = [line.strip() for line in workflow.splitlines() if line.strip().startswith("- name: ")]
        self.assertLess(steps.index("- name: Collect the files the image takes"),
                        steps.index("- name: Compare with the published library"))
        self.assertLess(steps.index("- name: Compare with the published library"),
                        steps.index("- name: Keep the native files"))


if __name__ == "__main__":
    unittest.main()
