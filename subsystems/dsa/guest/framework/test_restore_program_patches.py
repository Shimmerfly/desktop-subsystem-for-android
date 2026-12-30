"""Tests for the fs_mgr patch that asks vold for a restore of /data only when there is one
(system/core 0001 on Android 16, system/fs/fs_mgr 0001 on Android 17), in libfs_mgr.

fs_mgr ran "vdc checkpoint restoreCheckpoint" in every start, and only the start after an update that was
cut has something to put back. In that one the restore has to come before anything looks at the file
system, so the patch may leave out the program and nothing else: these tests build the function it adds and
give it devices of each kind. Whether the patches apply to the pinned source is checked by
.github/scripts/framework/check-patches.sh in the framework build."""

import json
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
sys.path.insert(0, str(HERE))
import framework_lock  # noqa: E402

NAME = "0001-ask-for-a-restore-only-when-there-is-one.patch"
# Android 17 has fs_mgr in a project of its own.
SOURCES = {"android16": ("system/core", "fs_mgr/fs_mgr.cpp"), "android17": ("system/fs/fs_mgr", "fs_mgr.cpp")}

# What the function uses of libbase and of fs_mgr's own header.
HARNESS = r"""
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <cstdint>
#include <iostream>
#include <string>
#ifndef TEMP_FAILURE_RETRY
#define TEMP_FAILURE_RETRY(e) (e)
#endif
#define PWARNING std::cerr
struct unique_fd {
    int fd;
    explicit unique_fd(int f) : fd(f) {}
    ~unique_fd() { if (fd >= 0) close(fd); }
    operator int() const { return fd; }
};
namespace android::base {
static bool ReadFullyAtOffset(int fd, void* data, size_t size, off_t at) {
    return pread(fd, data, size, at) == static_cast<ssize_t>(size);
}
}
%s
int main(int, char** argv) { std::cout << HasCheckpointToRestore(argv[1]) << std::endl; }
"""


def versions():
    """Every Android release DSA ships an image of, as subsystems/dsa/android-versions.json lists them."""
    majors = json.loads((REPO / "subsystems/dsa/android-versions.json").read_text(encoding="utf-8"))["supported_majors"]
    return [f"android{major}" for major in majors]


def patch(android):
    project, _ = SOURCES[android]
    return (HERE / "patches" / project / android / NAME).read_text(encoding="utf-8").replace("\r\n", "\n")


def changed(text, marker):
    return [line[1:] for line in text.splitlines()
            if line.startswith(marker) and not line.startswith(("+++ ", "--- "))]


class RestoreProgramPatchTests(unittest.TestCase):
    def test_nfr4_every_supported_android_has_the_same_patch_for_its_own_source(self):
        changes = set()
        for android in versions():
            with self.subTest(android=android):
                text = patch(android)
                project, source = SOURCES[android]
                pinned = next(p for v in framework_lock.load()["versions"] if v["android"] == android
                              for p in v["projects"] if p["path"] == project)
                self.assertIn(f"Applies to {project} at {pinned['commit']}", text)
                self.assertEqual(re.findall(r"^\+\+\+ b/(.*)$", text, re.M), [source])
            changes.add(("\n".join(changed(text, "+")), "\n".join(changed(text, "-"))))
        self.assertEqual(len(changes), 1)

    def test_fr51_the_restore_stays_where_it_was_ahead_of_the_checkpoint(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android)
                # One condition is all that goes, and it comes back with the look at the device behind it.
                self.assertEqual(changed(text, "-"),
                                 ["        if (entry->fs_mgr_flags.checkpoint_blk && !metadata_encrypted_) {"])
                self.assertEqual(changed(text, "+")[-2:], [
                    "        if (entry->fs_mgr_flags.checkpoint_blk && !metadata_encrypted_ &&",
                    "            HasCheckpointToRestore(entry->blk_device)) {"])
                # The call itself is Android's own line, unchanged.
                self.assertIn('\n             call_vdc({"checkpoint", "restoreCheckpoint", entry->blk_device}, nullptr);\n',
                              text)

    def test_fr51_vold_is_asked_for_each_device_it_could_put_back_and_for_one_nobody_can_read(self):
        compiler = shutil.which("c++") or shutil.which("g++")
        if compiler is None or sys.platform == "win32":
            self.skipTest("there is no C++ compiler for Linux here")
        added = "\n".join(changed(patch("android17"), "+"))
        function = added[added.index("static bool HasCheckpointToRestore"):]
        function = function[:function.index("\n}\n") + 3]
        superblock = bytes(1024) + bytes(0x38) + b"\x53\xef" + bytes(3014)
        devices = {
            # dm-bow's log, and one vold was cut in: kMagic and kPartialRestoreMagic, as the processor writes them.
            "log": (struct.pack("<I", 0x00574F42) + bytes(4092), True),
            "partly restored": (struct.pack("<I", 0x00424F57) + bytes(4092), True),
            "ext4": (superblock, False),
            "wiped": (bytes(4096), False),
            "all ones": (b"\xff" * 4096, False),
            "too short to say": (b"BO", True),
            "not there": (None, True),
        }
        with tempfile.TemporaryDirectory() as tmp:
            program = Path(tmp) / "look"
            source = Path(tmp) / "look.cpp"
            source.write_text(HARNESS % function)
            subprocess.run([compiler, "-std=c++17", "-Wall", "-Wextra", "-Werror", "-o", str(program), str(source)],
                           check=True)
            for name, (data, asked) in devices.items():
                with self.subTest(device=name):
                    device = Path(tmp) / name
                    if data is not None:
                        device.write_bytes(data)
                    said = subprocess.run([str(program), str(device)], check=True, capture_output=True, text=True)
                    self.assertEqual(said.stdout.strip(), "1" if asked else "0")
                    if data is not None:
                        self.assertEqual(device.read_bytes(), data)

    def test_nfr5_the_published_init_finds_everything_it_needs_in_the_library(self):
        # init and vold are the published build's and load this library: nothing starts without it.
        name = "SYSTEM/lib64/libfs_mgr.so"
        self.assertEqual(framework_lock.OUTPUTS[name], "system/lib64/libfs_mgr.so")
        self.assertIn(name, framework_lock.PUBLISHED_OUTPUTS)
        pins = [version["published"][arch][name] for version in framework_lock.load()["versions"]
                for arch in framework_lock.ARCHES]
        self.assertEqual(len(set(pins)), len(pins))


class RestoreProgramSourceTests(unittest.TestCase):
    def test_nfr4_what_libfs_mgr_is_built_from_is_fetched(self):
        # Worked out from the Android.bp of both releases before the first build.
        for version in framework_lock.load()["versions"]:
            with self.subTest(android=version["android"]):
                projects = {p["path"]: p for p in version["projects"]}
                for whole in ["external/avb", "external/fec", "system/gsid", "system/logging"]:
                    self.assertNotIn("cone", projects[whole], whole)
                for path, folders in {"external/e2fsprogs": ["lib"], "external/squashfs-tools": ["squashfs-tools"],
                                      "system/core": ["libcrypto_utils"],
                                      "system/extras": ["ext4_utils", "libfec", "libfscrypt", "squashfs_utils"]}.items():
                    for folder in folders:
                        self.assertIn(folder, projects[path]["cone"], path)
                project, source = SOURCES[version["android"]]
                if "/" in source:
                    self.assertIn(source.split("/")[0], projects[project]["cone"])
                else:
                    self.assertNotIn("cone", projects[project])


if __name__ == "__main__":
    unittest.main()
