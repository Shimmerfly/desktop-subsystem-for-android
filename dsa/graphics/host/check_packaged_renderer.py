# /// script
# requires-python = ">=3.11"
# ///
"""Checks that a packaged DSA carries the graphics renderer inside dsa-gfx, not beside it.

gfxstream is linked statically into dsa-gfx, so every file to sign is a program DSA builds and
no library can be swapped beside it. Given what a package installs (the Windows installer's
folder, DSA.app, or a Linux package's staged tree), this fails when:

- any file there is a gfxstream library (gfxstream_backend.dll, libgfxstream_backend.so,
  libgfxstream_backend.dylib, or the renderer's static archive);
- dsa-gfx (dsa-gfx.exe on Windows) is missing, imports a gfxstream library (its PE import table,
  its ELF DT_NEEDED entries, or its Mach-O LC_LOAD_DYLIB commands), or does not hold the
  renderer's own code.

It reads the binaries itself, so it needs no dumpbin, readelf or otool.

  check_packaged_renderer.py <installed folder> [--without-renderer]

--without-renderer is for a test package built without the renderer: its dsa-gfx need not hold
the renderer, and nothing may ship beside it all the same.
"""

import argparse
import re
import struct
import sys
from pathlib import Path

# The renderer features dsa_gfx_init starts gfxstream with (dsa_gfx_backend.cpp): dsa-gfx holds
# this text once the renderer is linked into it.
RENDERER_MARKER = b"VirtioGpuNext:disabled"

# What a gfxstream library is called on any host, as a file or as an import.
LIBRARY = re.compile(
    r"(^|[\\/])(lib)?(gfxstream_backend|dsa_gfx_backend)[^\\/]*\.(dll|so(\.\d+)*|dylib|lib|a)$",
    re.IGNORECASE)

PROGRAMS = ("dsa-gfx.exe", "dsa-gfx")


def is_library(name: str) -> bool:
    return bool(LIBRARY.search(name))


def pe_imports(data: bytes) -> list:
    """The DLL names a PE file's import table names."""
    if data[:2] != b"MZ":
        raise ValueError("not a PE file")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe:pe + 4] != b"PE\0\0":
        raise ValueError("not a PE file")
    sections = struct.unpack_from("<H", data, pe + 6)[0]
    optional_size = struct.unpack_from("<H", data, pe + 20)[0]
    optional = pe + 24
    magic = struct.unpack_from("<H", data, optional)[0]
    directories = optional + (112 if magic == 0x20B else 96)
    import_rva = struct.unpack_from("<I", data, directories + 8)[0]
    section_table = optional + optional_size

    def offset_of(rva: int) -> int:
        for i in range(sections):
            entry = section_table + 40 * i
            size, address, raw_size, raw = struct.unpack_from("<IIII", data, entry + 8)
            if address <= rva < address + max(size, raw_size):
                return raw + rva - address
        raise ValueError(f"RVA {rva:#x} is in no section")

    names = []
    if import_rva == 0:
        return names
    entry = offset_of(import_rva)
    while True:
        lookup, _, _, name_rva, thunks = struct.unpack_from("<IIIII", data, entry)
        if lookup == 0 and name_rva == 0 and thunks == 0:
            return names
        start = offset_of(name_rva)
        names.append(data[start:data.index(b"\0", start)].decode("ascii", "replace"))
        entry += 20


def elf_needed(data: bytes) -> list:
    """The libraries an ELF file's dynamic section needs (DT_NEEDED)."""
    if data[:4] != b"\x7fELF":
        raise ValueError("not an ELF file")
    wide = data[4] == 2
    order = "<" if data[5] == 1 else ">"
    if wide:
        shoff, = struct.unpack_from(order + "Q", data, 0x28)
        shentsize, shnum = struct.unpack_from(order + "HH", data, 0x3A)
    else:
        shoff, = struct.unpack_from(order + "I", data, 0x20)
        shentsize, shnum = struct.unpack_from(order + "HH", data, 0x2E)

    def section(i: int):
        base = shoff + i * shentsize
        if wide:
            _, kind, _, _, offset, size, link, _, _, entsize = struct.unpack_from(
                order + "IIQQQQIIQQ", data, base)
        else:
            _, kind, _, _, offset, size, link, _, _, entsize = struct.unpack_from(
                order + "IIIIIIIIII", data, base)
        return kind, offset, size, link, entsize

    needed = []
    for i in range(shnum):
        kind, offset, size, link, entsize = section(i)
        if kind != 6:  # SHT_DYNAMIC
            continue
        _, strings, _, _, _ = section(link)
        step = entsize or (16 if wide else 8)
        for at in range(offset, offset + size, step):
            tag, value = struct.unpack_from(order + ("qQ" if wide else "iI"), data, at)
            if tag == 0:
                break
            if tag == 1:  # DT_NEEDED
                start = strings + value
                needed.append(data[start:data.index(b"\0", start)].decode("utf-8", "replace"))
    return needed


def macho_dylibs(data: bytes) -> list:
    """The libraries a Mach-O file (or each slice of a universal one) loads."""
    magic, = struct.unpack_from(">I", data, 0)
    if magic in (0xCAFEBABE, 0xCAFEBABF):
        wide = magic == 0xCAFEBABF
        count, = struct.unpack_from(">I", data, 4)
        dylibs = []
        for i in range(count):
            if wide:
                _, _, offset, size, _, _ = struct.unpack_from(">IIQQII", data, 8 + 32 * i)
            else:
                _, _, offset, size, _ = struct.unpack_from(">IIIII", data, 8 + 20 * i)
            dylibs += [d for d in macho_dylibs(data[offset:offset + size]) if d not in dylibs]
        return dylibs
    little, = struct.unpack_from("<I", data, 0)
    if little not in (0xFEEDFACE, 0xFEEDFACF):
        raise ValueError("not a Mach-O file")
    header = 32 if little == 0xFEEDFACF else 28
    commands, = struct.unpack_from("<I", data, 16)
    dylibs = []
    at = header
    for _ in range(commands):
        command, size = struct.unpack_from("<II", data, at)
        # LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB, LC_REEXPORT_DYLIB, LC_LAZY_LOAD_DYLIB,
        # LC_LOAD_UPWARD_DYLIB
        if command in (0xC, 0x80000018, 0x8000001F, 0x20, 0x80000023):
            name_offset, = struct.unpack_from("<I", data, at + 8)
            start = at + name_offset
            end = data.index(b"\0", start)
            dylibs.append(data[start:min(end, at + size)].decode("utf-8", "replace"))
        at += size
    return dylibs


def imports_of(data: bytes) -> list:
    """What a program loads, whichever of the three formats it is."""
    if data[:2] == b"MZ":
        return pe_imports(data)
    if data[:4] == b"\x7fELF":
        return elf_needed(data)
    return macho_dylibs(data)


def problems_in(folder: Path, renderer: bool = True) -> list:
    """What is wrong with `folder`; with `renderer` false (a test package built without the
    renderer), dsa-gfx need not hold it, but no library may ship beside it either."""
    problems = []
    for path in sorted(folder.rglob("*")):
        if path.is_file() and is_library(path.name):
            problems.append(f"{path.relative_to(folder)} is a gfxstream library; the renderer "
                            "is linked into dsa-gfx and no library ships beside it")
    programs = [p for p in folder.rglob("*") if p.is_file() and p.name in PROGRAMS]
    if not programs:
        problems.append(f"there is no dsa-gfx in {folder}")
    for program in programs:
        data = program.read_bytes()
        try:
            imports = imports_of(data)
        except (ValueError, struct.error) as error:
            problems.append(f"{program.relative_to(folder)} cannot be read: {error}")
            continue
        for name in imports:
            if is_library(name) or "gfxstream" in name.lower():
                problems.append(f"{program.relative_to(folder)} imports {name}")
        if renderer and RENDERER_MARKER not in data:
            problems.append(f"{program.relative_to(folder)} does not hold the renderer: it was "
                            "built without the gfxstream feature")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("folder", type=Path)
    parser.add_argument("--without-renderer", action="store_true",
                        help="a test package whose dsa-gfx was built without the renderer")
    args = parser.parse_args()
    problems = problems_in(args.folder, renderer=not args.without_renderer)
    for problem in problems:
        print(problem, file=sys.stderr)
    if not problems:
        held = "" if args.without_renderer else "dsa-gfx holds the renderer, and "
        print(f"{args.folder}: {held}no gfxstream library is there")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
