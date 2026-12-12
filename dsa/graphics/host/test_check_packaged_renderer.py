"""Tests for check_packaged_renderer.py, on small PE, ELF and Mach-O files made here."""

import importlib.util
import struct
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
LOADER = importlib.util.spec_from_file_location("check", HERE / "check_packaged_renderer.py")
check = importlib.util.module_from_spec(LOADER)
LOADER.loader.exec_module(check)


def pe_with_imports(names: list, marker: bool) -> bytes:
    """A PE32+ file whose import table names `names`."""
    data = bytearray(0x800)
    data[0:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 0x40)
    data[0x40:0x44] = b"PE\0\0"
    coff = 0x44
    struct.pack_into("<HHIIIHH", data, coff, 0x8664, 1, 0, 0, 0, 240, 0x22)
    optional = coff + 20
    struct.pack_into("<H", data, optional, 0x20B)
    directories = optional + 112
    struct.pack_into("<II", data, directories + 8, 0x1000, 20 * (len(names) + 1))
    section = optional + 240
    data[section:section + 8] = b".idata\0\0"
    struct.pack_into("<IIII", data, section + 8, 0x400, 0x1000, 0x400, 0x400)
    strings = 0x1100
    for i, name in enumerate(names):
        struct.pack_into("<IIIII", data, 0x400 + 20 * i, 0x1200, 0, 0, strings, 0x1200)
        raw = 0x400 + strings - 0x1000
        data[raw:raw + len(name) + 1] = name.encode() + b"\0"
        strings += len(name) + 1
    if marker:
        data += check.RENDERER_MARKER
    return bytes(data)


def elf_with_needed(names: list, marker: bool) -> bytes:
    """An ELF64 file whose dynamic section needs `names`."""
    dynstr = b"\0" + b"".join(name.encode() + b"\0" for name in names)
    offsets, at = [], 1
    for name in names:
        offsets.append(at)
        at += len(name) + 1
    dynamic = b"".join(struct.pack("<qQ", 1, off) for off in offsets) + struct.pack("<qQ", 0, 0)
    header = 64
    dynstr_at = header
    dynamic_at = dynstr_at + len(dynstr)
    shoff = dynamic_at + len(dynamic)
    data = bytearray(shoff + 3 * 64)
    data[0:4] = b"\x7fELF"
    data[4], data[5] = 2, 1
    struct.pack_into("<Q", data, 0x28, shoff)
    struct.pack_into("<HH", data, 0x3A, 64, 3)
    data[dynstr_at:dynstr_at + len(dynstr)] = dynstr
    data[dynamic_at:dynamic_at + len(dynamic)] = dynamic
    struct.pack_into("<IIQQQQIIQQ", data, shoff + 64, 0, 3, 0, 0, dynstr_at, len(dynstr),
                     0, 0, 1, 0)
    struct.pack_into("<IIQQQQIIQQ", data, shoff + 128, 0, 6, 0, 0, dynamic_at, len(dynamic),
                     1, 0, 8, 16)
    if marker:
        data += check.RENDERER_MARKER
    return bytes(data)


def packed_version(text: str) -> int:
    major, minor, patch = check.version_parts(text)
    return major << 16 | minor << 8 | patch


def macho_with_dylibs(names: list, marker: bool, minimum: str = None) -> bytes:
    """A 64-bit Mach-O file that loads `names`, linked for macOS `minimum` (the app's own
    when not given; "" for a file that says none)."""
    if minimum is None:
        minimum = check.app_macos_version()
    commands = b""
    count = len(names)
    if minimum:
        commands += struct.pack("<IIIIII", 0x32, 24, 1, packed_version(minimum),
                                packed_version(minimum), 0)
        count += 1
    for name in names:
        text = name.encode() + b"\0"
        size = (24 + len(text) + 7) // 8 * 8
        commands += struct.pack("<IIIIII", 0xC, size, 24, 2, 0x10000, 0x10000)
        commands += text + b"\0" * (size - 24 - len(text))
    header = struct.pack("<IiiIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, count, len(commands),
                         0, 0)
    data = header + commands
    if marker:
        data += check.RENDERER_MARKER
    return data


class PackagedRendererTests(unittest.TestCase):
    def folder(self, files: dict) -> Path:
        directory = Path(tempfile.mkdtemp())
        self.addCleanup(lambda: __import__("shutil").rmtree(directory, ignore_errors=True))
        for name, data in files.items():
            path = directory / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        return directory

    def test_pr3_imports_are_read_from_each_format(self):
        self.assertEqual(check.pe_imports(pe_with_imports(["KERNEL32.dll", "vulkan-1.dll"],
                                                          False)),
                         ["KERNEL32.dll", "vulkan-1.dll"])
        self.assertEqual(check.elf_needed(elf_with_needed(["libc.so.6", "libstdc++.so.6"],
                                                          False)),
                         ["libc.so.6", "libstdc++.so.6"])
        self.assertEqual(check.macho_dylibs(macho_with_dylibs(["/usr/lib/libc++.1.dylib"],
                                                              False)),
                         ["/usr/lib/libc++.1.dylib"])

    def test_pr3_a_macos_dsa_gfx_linked_for_another_macos_than_the_app_fails(self):
        # rustc's own default is macOS 11.0 on arm64, older than the archive's objects, and the
        # linker warned on every one of them.
        name = "DSA.app/Contents/MacOS/dsa-gfx"
        for minimum in ("11.0", "14.0", ""):
            with self.subTest(minimum or "none"):
                problems = check.problems_in(self.folder({
                    name: macho_with_dylibs(["/usr/lib/libSystem.B.dylib"], True, minimum)}))
                self.assertEqual(len(problems), 1, problems)
                self.assertIn(check.app_macos_version(), problems[0])
        self.assertEqual(check.macho_minimum_macos(macho_with_dylibs([], False, "13.0")),
                         ["13.0.0"])

    def test_pr3_the_app_and_its_helpers_declare_one_macos(self):
        # The renderer's archive is built for the version the app's Info.plist declares
        # (dsa/graphics/host/CMakeLists.txt reads it); every other bundle DSA makes says the same.
        declared = check.app_macos_version()
        macos = HERE.parents[1] / "host/platform/macos"
        for plist in sorted((macos / "packaging").glob("*Info.plist")):
            with self.subTest(plist.name):
                text = plist.read_text(encoding="utf-8")
                self.assertIn(f"<key>LSMinimumSystemVersion</key>\n\t<string>{declared}</string>",
                              text.replace("\r\n", "\n"))
        stubs = (macos / "src/shell/app_stubs.rs").read_text(encoding="utf-8")
        self.assertEqual(stubs.count(f"<string>{declared}</string>"),
                         stubs.count("<key>LSMinimumSystemVersion</key>"))
        cmake = (HERE / "CMakeLists.txt").read_text(encoding="utf-8")
        self.assertIn("packaging/Info.plist", cmake)
        self.assertNotIn("CMAKE_OSX_DEPLOYMENT_TARGET=",
                         (HERE / "build-macos.sh").read_text(encoding="utf-8"))

    def test_pr3_the_macos_programs_are_linked_for_the_macos_the_app_declares(self):
        # With the renderer or without it: a package built without it is checked the same way.
        build = (HERE.parents[1] / "host/platform/macos/build.rs").read_text(encoding="utf-8")
        self.assertIn("packaging/Info.plist", build)
        self.assertIn("<key>LSMinimumSystemVersion</key>", build)
        self.assertIn("cargo:rustc-env=MACOSX_DEPLOYMENT_TARGET={target}", build)

    def test_pr3_a_package_with_the_renderer_linked_into_dsa_gfx_passes(self):
        for name, program in (
                ("DSA/dsa-gfx.exe", pe_with_imports(["KERNEL32.dll", "MSVCP140.dll"], True)),
                ("usr/lib/dsa/bin/dsa-gfx", elf_with_needed(["libc.so.6"], True)),
                ("DSA.app/Contents/MacOS/dsa-gfx",
                 macho_with_dylibs(["/usr/lib/libSystem.B.dylib"], True))):
            with self.subTest(name):
                self.assertEqual(check.problems_in(self.folder({name: program})), [])

    def test_pr3_a_gfxstream_library_beside_dsa_gfx_fails(self):
        for library in ("DSA/gfxstream_backend.dll", "usr/lib/dsa/bin/libgfxstream_backend.so",
                        "DSA.app/Contents/Frameworks/libgfxstream_backend.dylib",
                        "DSA/dsa_gfx_backend.lib"):
            with self.subTest(library):
                folder = self.folder({
                    "dsa-gfx.exe": pe_with_imports(["KERNEL32.dll"], True),
                    library: b"library",
                })
                problems = check.problems_in(folder)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn(Path(library).name, problems[0])

    def test_pr3_dsa_gfx_that_imports_gfxstream_fails(self):
        for name, program in (
                ("dsa-gfx.exe", pe_with_imports(["gfxstream_backend.dll"], True)),
                ("dsa-gfx", elf_with_needed(["libgfxstream_backend.so"], True)),
                ("dsa-gfx",
                 macho_with_dylibs(["@rpath/libgfxstream_backend.dylib"], True))):
            with self.subTest(name):
                problems = check.problems_in(self.folder({name: program}))
                self.assertEqual(len(problems), 1, problems)
                self.assertIn("imports", problems[0])

    def test_pr3_dsa_gfx_built_without_the_renderer_fails(self):
        folder = self.folder({"dsa-gfx.exe": pe_with_imports(["KERNEL32.dll"], False)})
        problems = check.problems_in(folder)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("does not hold the renderer", problems[0])
        # A test package built without the renderer passes, as long as nothing ships beside
        # dsa-gfx.
        self.assertEqual(check.problems_in(folder, renderer=False), [])
        (folder / "gfxstream_backend.dll").write_bytes(b"")
        self.assertEqual(len(check.problems_in(folder, renderer=False)), 1)

    def test_pr3_a_package_without_dsa_gfx_fails(self):
        problems = check.problems_in(self.folder({"dsa-wm.exe": b"MZ"}))
        self.assertEqual(problems, [problems[0]])
        self.assertIn("there is no dsa-gfx", problems[0])

    def test_pr3_headers_and_other_files_are_not_taken_for_libraries(self):
        for name in ("include/gfxstream/dsa_gfx_backend.h", "licenses/gfxstream.txt",
                     "libvulkan.dylib", "libMoltenVK.dylib"):
            with self.subTest(name):
                self.assertFalse(check.is_library(name))


if __name__ == "__main__":
    unittest.main()
