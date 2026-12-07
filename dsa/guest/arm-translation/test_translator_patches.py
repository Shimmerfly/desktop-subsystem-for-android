"""Tests for DSA's patches to the translator (patches/), without building it: the build applies
them exactly (apply-patches.py), and the host tests the patches add run in the "Translator
build" workflow.

The SHA-512 patch is checked here as well, by meaning: the formulas it writes into the
interpreter, read back out of the patch and run in Python on the instructions' own register
layout, give FIPS 180-4's SHA-512 for every message, and the formulas it removes do not.

So is the GLsync change: the proxy tables the patch writes are read back, and a model of the
trampoline's pointer check (it applies only to a pointer first parameter) shows that a GLsync
of 0x1 reaches the host unchanged and makes no "BAD proxy" line, while a real pointer
parameter keeps its check, reported once per process.
"""

import hashlib
import math
import re
import struct
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import digitalis_lock  # noqa: E402

SHA512_PATCH = "0001-interpreter-sha512h-and-sha512h2-as-the-arm-arm-defines-them.patch"
PROXY_LOG_PATCH = "0002-name-the-host-function-in-bad-proxy-lines.patch"
PROXY_ONCE_PATCH = "0003-report-a-bad-first-pointer-argument-once-per-process.patch"
MTE_PATCH = "0004-lite-translator-compile-the-mte-tag-loads-and-stores.patch"
STXP_PATCH = "0005-lite-translator-store-exclusive-pair-within-the-temp-reserve.patch"
MONITOR_PATCH = "0006-interpreter-key-the-exclusive-monitor-on-the-untagged-address.patch"
BATCH_PATCH = "0007-interpreter-hand-untranslated-code-back-to-dispatch.patch"
DISPATCH_LOG_PATCH = "0008-dispatch-watchdog-into-the-trace-only.patch"
SPLIT_PATCH = "0009-heavy-optimizer-move-every-address-at-a-block-split.patch"
TRANSLATOR_PATCHES = [
    SHA512_PATCH,
    PROXY_LOG_PATCH,
    PROXY_ONCE_PATCH,
    MTE_PATCH,
    STXP_PATCH,
    MONITOR_PATCH,
    BATCH_PATCH,
    DISPATCH_LOG_PATCH,
    SPLIT_PATCH,
]
NATIVE_BRIDGE_SUPPORT = "frameworks/libs/native_bridge_support"
GL_SYNC_PATCH = "0001-gles-proxies-pass-sync-object-handles-as-integers.patch"

# The GLES functions whose first parameter is a sync object: a GLsync, or for the KHR_debug
# pointer-label functions the ptr that identifies one.
SYNC_FIRST = ["glClientWaitSync", "glDeleteSync", "glGetSynciv", "glIsSync", "glWaitSync",
              "glObjectPtrLabel", "glGetObjectPtrLabel"]
SYNC_FIRST = sorted(SYNC_FIRST + [n + "APPLE" for n in SYNC_FIRST[:5]]
                    + [n + "KHR" for n in SYNC_FIRST[5:]])
# The three tables: libGLESv2 and libGLESv3 for symbols the app links or looks up, libEGL's
# for the functions eglGetProcAddress returns (Unity takes GLES 3 entry points this way).
GL_TABLES = ["android_api/libGLESv2/proxy/trampolines_arm64_to_x86_64-inl.h",
             "android_api/libGLESv3/proxy/trampolines_arm64_to_x86_64-inl.h",
             "android_api/libEGL/proxy/opengl_trampolines-inl.h"]
# The lite translator reserves this many temps for one instruction (allocator.h).
RESERVED_TEMPS = 6

# The lines of the SHA512H and SHA512H2 cases, as the patch writes them and as the pinned
# translator had them.
FIXED_H = [
    "uint64_t hi = ch(m[1], n[0], n[1]) + big_sigma1(m[1]) + d[1];",
    "uint64_t t = hi + m[0];",
    "out[1] = hi;",
    "out[0] = ch(t, m[1], n[0]) + big_sigma1(t) + d[0];",
]
FIXED_H2 = [
    "uint64_t hi = maj(n[0], m[1], m[0]) + big_sigma0(m[0]) + d[1];",
    "out[1] = hi;",
    "out[0] = maj(hi, m[0], m[1]) + big_sigma0(hi) + d[0];",
]
PINNED_H = [
    "uint64_t e = m[0], f = n[0], g = n[1];",
    "uint64_t tmp = ((e & f) ^ (~e & g)) + big_sigma1(e) + d[1];",
    "out[1] = d[0] + tmp;",
    "out[0] = tmp;",
]
PINNED_H2 = [
    "uint64_t new_d1 =",
    "d[1] + big_sigma0(n[0]) + maj(n[0], m[0], m[1]);",
    "uint64_t new_d0 =",
    "d[0] + big_sigma0(new_d1) + maj(new_d1, n[0], m[0]);",
    "out[0] = new_d0;",
    "out[1] = new_d1;",
]

MASK = (1 << 64) - 1


def ror(x, n):
    return ((x >> n) | (x << (64 - n))) & MASK


def big_sigma0(x):
    return ror(x, 28) ^ ror(x, 34) ^ ror(x, 39)


def big_sigma1(x):
    return ror(x, 14) ^ ror(x, 18) ^ ror(x, 41)


def ch(x, y, z):
    return (x & y) ^ (~x & z)


def maj(a, b, c):
    return (a & b) ^ (a & c) ^ (b & c)


def instruction(lines):
    """The instruction the C++ `lines` compute, as a Python function of the lanes of Vd, Vn
    and Vm (lane 0 first), returning Vd's new lanes. Only the integer expressions of the
    lines are taken; `uint64_t` arithmetic wraps, so every result is masked."""
    body = []
    pending = ""
    for line in lines:
        line = pending + re.sub(r"~(\w+)", r"(MASK ^ \1)", line.replace("uint64_t ", ""))
        if not line.endswith(";"):
            pending = line
            continue
        pending = ""
        name, value = (part.strip() for part in line[:-1].split("=", 1))
        if " = " in value:  # a declaration list: e = m[0], f = n[0], g = n[1]
            body.append(f"{name} = {value.split(',')[0]}")
            for extra in value.split(",")[1:]:
                body.append(extra.strip())
        else:
            body.append(f"{name} = ({value}) & MASK")
    source = "def run(d, n, m):\n    out = [d[0], d[1]]\n" + "".join(f"    {b}\n" for b in body)
    source += "    return out[0], out[1]\n"
    scope = {"MASK": MASK, "ch": ch, "maj": maj, "big_sigma0": big_sigma0, "big_sigma1": big_sigma1}
    exec(source, scope)  # noqa: S102 - the lines come from this file
    return scope["run"]


def su0(d, n):
    def s0(x):
        return ror(x, 1) ^ ror(x, 8) ^ (x >> 7)
    return (d[0] + s0(d[1])) & MASK, (d[1] + s0(n[0])) & MASK


def su1(d, n, m):
    def s1(x):
        return ror(x, 19) ^ ror(x, 61) ^ (x >> 6)
    return (d[0] + s1(n[0]) + m[0]) & MASK, (d[1] + s1(n[1]) + m[1]) & MASK


# SHA-512's round constants and initial state: the first 64 bits of the fractional parts of the
# cube roots of the first 80 primes and of the square roots of the first 8, computed rather than
# copied.


def _primes(count):
    found = []
    candidate = 2
    while len(found) < count:
        if all(candidate % p for p in found):
            found.append(candidate)
        candidate += 1
    return found


def _icbrt(n):
    x = 1 << ((n.bit_length() + 2) // 3)
    while True:
        y = (2 * x + n // (x * x)) // 3
        if y >= x:
            return x
        x = y


K = [_icbrt(p << 192) & MASK for p in _primes(80)]
IV = [math.isqrt(p << 128) & MASK for p in _primes(8)]


def sha512(data, h, h2):
    """SHA-512 of `data` made only from the four SHA-512 instructions, EXT and vector adds, in
    the order the Linux kernel's sha512-ce-core.S uses them (OpenSSL's sha512-armv8 is the
    same)."""
    def add(a, b):
        return (a[0] + b[0]) & MASK, (a[1] + b[1]) & MASK

    def ext8(a, b):
        return a[1], b[0]

    length = len(data) * 8
    data = data + b"\x80" + b"\0" * ((111 - len(data)) % 128) + struct.pack(">QQ", 0, length)
    state = list(IV)
    for offset in range(0, len(data), 128):
        words = struct.unpack(">16Q", data[offset:offset + 128])
        msg = [(words[2 * i], words[2 * i + 1]) for i in range(8)]
        v = [(state[2 * i], state[2 * i + 1]) for i in range(4)] + [None]
        r = [0, 1, 2, 3, 4]
        for k in range(40):
            i0, i1, i2, i3, i4 = r
            in0, in1, in2, in3, in4 = k % 8, (k + 1) % 8, (k + 7) % 8, (k + 4) % 8, (k + 5) % 8
            t5 = add((K[2 * k], K[2 * k + 1]), msg[in0])
            t6 = ext8(v[i2], v[i3])
            t5 = ext8(t5, t5)
            t7 = ext8(v[i1], v[i2])
            v[i3] = add(v[i3], t5)
            if k < 32:
                t25 = ext8(msg[in3], msg[in4])
                msg[in0] = su0(msg[in0], msg[in1])
            v[i3] = h(v[i3], t6, t7)
            if k < 32:
                msg[in0] = su1(msg[in0], msg[in2], t25)
            v[i4] = add(v[i1], v[i3])
            v[i3] = h2(v[i3], v[i1], v[i0])
            r = [i3, i0, i4, i2, i1]
        out = []
        for j in range(4):
            lo, hi = v[r[j]]
            out += [(state[2 * j] + lo) & MASK, (state[2 * j + 1] + hi) & MASK]
        state = out
    return struct.pack(">8Q", *state)


MESSAGES = [b"", b"abc", b"a" * 111, b"a" * 112, b"The quick brown fox jumps over the lazy dog" * 7]


def patch_lines(patch, sign):
    """The lines a patch adds (`+`) or removes (`-`), stripped."""
    return [line[1:].strip() for line in patch.read_text(encoding="utf-8").splitlines()
            if line.startswith(sign) and not line.startswith(sign * 3)]


def file_lines(patch, path_end, sign):
    """The lines a patch adds or removes in the file whose path ends with `path_end`."""
    found, current = [], None
    for line in patch.read_text(encoding="utf-8").splitlines():
        if line.startswith("diff --git "):
            current = line.split(" b/", 1)[1]
        elif current and current.endswith(path_end) and line.startswith(sign) \
                and not line.startswith(sign * 3):
            found.append(line[1:].rstrip())
    return found


def file_side(patch, path_end, sign):
    """One side of a patch's hunks in the file whose path ends with `path_end`: the context
    lines and the lines that side has (`-` for before the patch, `+` for after), in order."""
    found, current, in_hunk = [], None, False
    for line in patch.read_text(encoding="utf-8").splitlines():
        if line.startswith("diff --git "):
            current, in_hunk = line.split(" b/", 1)[1], False
        elif line.startswith("@@"):
            in_hunk = True
        elif in_hunk and current.endswith(path_end) and line[:1] in (" ", sign):
            found.append(line[1:].rstrip())
    return found


def between(lines, start, end):
    """The lines after the first that contains `start`, up to the next that contains `end`."""
    first = next(i for i, line in enumerate(lines) if start in line)
    last = next(i for i in range(first + 1, len(lines)) if end in lines[i])
    return lines[first + 1:last]


def project_patches(android):
    """{(project path, patch name): patch file} for one Android version."""
    return {(project, patch.name): patch for project, patch in digitalis_lock.patch_files(android)}


TABLE_ENTRY = re.compile(r'^\{"(\w+)", GetTrampolineFunc<(?:auto|[\w*]+)\(([^)]*)\)')


def table_entries(lines):
    """{function name: [parameter types]} for the proxy table lines given."""
    entries = {}
    for line in lines:
        match = TABLE_ENTRY.match(line)
        if match:
            entries[match.group(1)] = [p.strip() for p in match.group(2).split(",") if p.strip()]
    return entries


class Trampoline:
    """What TrampolineFuncGenerator::FuncImpl does with the first argument, as the patches
    leave it: the register goes to the host function unchanged whatever its type, and only a
    pointer first parameter is checked. Before patch 0003 every bad value was logged (two
    lines); after it, only the first in the process (one line)."""

    def __init__(self, once_per_process):
        self.once_per_process = once_per_process
        self.reported = False
        self.log = []

    def call(self, params, x0):
        first = params[0] if params else None
        if first is not None and first.endswith("*") and 0 < x0 < 0x10000:
            if not self.once_per_process:
                self.log += ["BAD proxy PRE-EXTRACT", "  x0=..."]
            elif not self.reported:
                self.reported = True
                self.log.append("BAD proxy PRE-EXTRACT")
        return x0  # what the host function receives


def decode_ldg(insn):
    """(rt, rn, offset) of an LDG, or None: 11011001 01 1 imm9 00 Rn Rt."""
    if insn & 0xFFE00C00 != 0xD9600000:
        return None
    imm9 = (insn >> 12) & 0x1FF
    imm9 -= (imm9 & 0x100) << 1
    return insn & 0x1F, (insn >> 5) & 0x1F, imm9 * 16


def decode_stlxp_x(insn):
    """(rs, rt, rt2, rn) of a 64-bit STLXP, or None: 1 1 001000 0 0 1 Rs 1 Rt2 Rn Rt."""
    if insn & 0xFFE08000 != 0xC8208000:
        return None
    return (insn >> 16) & 0x1F, insn & 0x1F, (insn >> 10) & 0x1F, (insn >> 5) & 0x1F


def apply_tbi(address):
    return address & 0x00FF_FFFF_FFFF_FFFF


class TranslatorPatchTests(unittest.TestCase):
    def setUp(self):
        self.lock = digitalis_lock.load()

    def test_fr25_the_constants_are_sha512_s(self):
        self.assertEqual(K[0], 0x428a2f98d728ae22)
        self.assertEqual(K[79], 0x6c44198c4a475817)
        self.assertEqual(IV[0], 0x6a09e667f3bcc908)
        self.assertEqual(IV[7], 0x5be0cd19137e2179)

    def test_fr25_every_version_patches_sha512h_and_sha512h2(self):
        for version in self.lock["versions"]:
            patches = dict((p.name, p) for _, p in digitalis_lock.patch_files(version["android"]))
            self.assertIn(SHA512_PATCH, patches, version["android"])
            added = patch_lines(patches[SHA512_PATCH], "+")
            removed = patch_lines(patches[SHA512_PATCH], "-")
            for line in FIXED_H + FIXED_H2:
                self.assertIn(line, added, f"{version['android']}: {line}")
            for line in PINNED_H + PINNED_H2:
                self.assertIn(line, removed, f"{version['android']}: {line}")
            # The host tests that guard it come with it.
            self.assertTrue(any("Sha512AbcBlockThroughTheInstructions" in line for line in added))

    def test_fr25_the_patched_sha512_instructions_compute_sha512(self):
        h, h2 = instruction(FIXED_H), instruction(FIXED_H2)
        for message in MESSAGES:
            self.assertEqual(sha512(message, h, h2), hashlib.sha512(message).digest(), message[:16])

    def test_fr25_the_pinned_sha512_instructions_did_not(self):
        # What SQLCipher met under translation: every digest wrong, so PBKDF2-HMAC-SHA512 gave
        # another key and the database's first page did not decrypt.
        h, h2 = instruction(PINNED_H), instruction(PINNED_H2)
        for message in MESSAGES:
            self.assertNotEqual(sha512(message, h, h2), hashlib.sha512(message).digest(), message[:16])

    def test_fr25_the_bad_proxy_line_names_the_host_function(self):
        for version in self.lock["versions"]:
            patches = dict((p.name, p) for _, p in digitalis_lock.patch_files(version["android"]))
            self.assertIn(PROXY_LOG_PATCH, patches, version["android"])
            added = "\n".join(patch_lines(patches[PROXY_LOG_PATCH], "+"))
            self.assertIn("BAD proxy PRE-EXTRACT", added)
            self.assertIn("sym=%s lib=%s", added)

    def test_fr25_each_patch_says_what_it_changes_before_its_diff(self):
        for version in self.lock["versions"]:
            for _, patch in digitalis_lock.patch_files(version["android"]):
                text = patch.read_text(encoding="utf-8")
                self.assertTrue(text.startswith("Subject: "), patch.name)
                self.assertGreater(text.index("diff --git"), text.index("\n\n"), patch.name)

    def test_fr25_every_android_version_carries_the_same_patches(self):
        expected = {(digitalis_lock.TRANSLATOR_PATH, name) for name in TRANSLATOR_PATCHES}
        expected.add((NATIVE_BRIDGE_SUPPORT, GL_SYNC_PATCH))
        for version in self.lock["versions"]:
            self.assertEqual(set(project_patches(version["android"])), expected, version["android"])

    def test_fr25_every_sync_object_parameter_is_an_integer_in_every_table(self):
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[(NATIVE_BRIDGE_SUPPORT, GL_SYNC_PATCH)]
            for table in GL_TABLES:
                where = f"{version['android']} {table}"
                before = table_entries(file_lines(patch, table, "-"))
                after = table_entries(file_lines(patch, table, "+"))
                # Exactly the sync object functions change, and only their first parameter.
                self.assertEqual(sorted(before), SYNC_FIRST, where)
                self.assertEqual(sorted(after), SYNC_FIRST, where)
                for name in SYNC_FIRST:
                    self.assertEqual(before[name][0], "void*", f"{where} {name}")
                    self.assertEqual(after[name][0], "uint64_t", f"{where} {name}")
                    self.assertEqual(before[name][1:], after[name][1:], f"{where} {name}")

    def test_fr25_a_gl_sync_of_0x1_passes_unchanged_and_makes_no_bad_proxy_line(self):
        # The owner's log: a glClientWaitSync and a glDeleteSync of GLsync 0x1 every frame.
        frames = 60
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[(NATIVE_BRIDGE_SUPPORT, GL_SYNC_PATCH)]
            for table in GL_TABLES:
                where = f"{version['android']} {table}"
                before = table_entries(file_lines(patch, table, "-"))
                after = table_entries(file_lines(patch, table, "+"))
                old, new = Trampoline(once_per_process=False), Trampoline(once_per_process=True)
                for _ in range(frames):
                    for name in ("glClientWaitSync", "glDeleteSync"):
                        self.assertEqual(old.call(before[name], 0x1), 0x1, where)
                        self.assertEqual(new.call(after[name], 0x1), 0x1, where)
                # What the log showed: two lines per call, four per frame.
                self.assertEqual(len(old.log), frames * 4, where)
                self.assertEqual(new.log, [], where)

    def test_fr25_a_bad_first_pointer_is_reported_once_per_process(self):
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[
                (digitalis_lock.TRANSLATOR_PATH, PROXY_ONCE_PATCH)]
            added = file_lines(patch, "function_wrappers.h", "+")
            removed = file_lines(patch, "function_wrappers.h", "-")
            # The check stays for a pointer first parameter, and logs only for the first bad
            # value in the process, in one line.
            self.assertTrue(any("&& TakeFirstBadProxyReport()" in line for line in added))
            self.assertEqual(sum("TRACE_AND_ALOGE(" in line for line in added), 1)
            self.assertTrue(any('"  x0=0x%lx' in line for line in removed))
            self.assertTrue(any("exchange(true" in line
                                for line in file_lines(patch, "base/tracing.cc", "+")))
            tests = "\n".join(file_lines(patch, "trampoline_func_generator_test_arm64.cc", "+"))
            for name in ("Fr25SyncHandleOfOnePassesThroughUnchanged",
                         "Fr25DeleteSyncOfOneReachesTheHost",
                         "Fr25SmallFirstPointerIsPassedOnAndReportedOnce"):
                self.assertIn(name, tests, version["android"])
        # The model: three small pointers in a row pass unchanged, and one line is logged.
        trampoline = Trampoline(once_per_process=True)
        for _ in range(3):
            self.assertEqual(trampoline.call(["void*"], 0x10), 0x10)
        self.assertEqual(len(trampoline.log), 1)

    def test_fr25_the_logged_ldg_jit_break_is_tested_compiled(self):
        # The owner's log named this instruction as "JIT break".
        self.assertEqual(decode_ldg(0xD9600108), (8, 8, 0))  # ldg x8, [x8]
        for version in self.lock["versions"]:
            mte = project_patches(version["android"])[(digitalis_lock.TRANSLATOR_PATH, MTE_PATCH)]
            tests = "\n".join(file_lines(mte, "exec_tests.cc", "+"))
            self.assertIn("0xd9600108", tests)
            self.assertIn("Fr25LdgCompilesAndMatchesTheInterpreter", tests)

    def test_fr25_the_lite_translator_compiles_mte_tag_loads_and_stores(self):
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[(digitalis_lock.TRANSLATOR_PATH, MTE_PATCH)]
            removed = file_lines(patch, "lite_translator_integer_ctrl.inc", "-")
            added = file_lines(patch, "lite_translator_integer_ctrl.inc", "+")
            self.assertIn("  void MteLoadStore(const Decoder::MteLoadStoreArgs&) { success_ = false; }",
                          removed)
            body = "\n".join(added)
            for opcode in ("kLdg", "kLdgm", "kStg", "kSt2g", "kStzg", "kStz2g", "kStgm", "kStzgm"):
                self.assertIn(f"case Op::{opcode}:", body, opcode)
            self.assertNotIn("success_ = false", body)

    def test_fr25_the_logged_stlxp_jit_breaks_are_tested_compiled(self):
        # The owner's log named these two instructions as "JIT break".
        self.assertEqual(decode_stlxp_x(0xC82BA801), (11, 1, 10, 0))  # stlxp w11, x1, x10, [x0]
        self.assertEqual(decode_stlxp_x(0xC830BC0D), (16, 13, 15, 0))  # stlxp w16, x13, x15, [x0]
        for version in self.lock["versions"]:
            stxp = project_patches(version["android"])[(digitalis_lock.TRANSLATOR_PATH, STXP_PATCH)]
            tests = "\n".join(file_lines(stxp, "exec_tests.cc", "+"))
            self.assertIn("0xc82ba801", tests)
            self.assertIn("0xc830bc0d", tests)
            self.assertIn("Fr25StlxpCompilesUnderRegisterPressure", tests)

    def test_fr25_store_exclusive_pair_fits_the_temp_reserve(self):
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[(digitalis_lock.TRANSLATOR_PATH, STXP_PATCH)]
            after = file_side(patch, "lite_translator_int_carry_excl.inc", "+")
            before = file_side(patch, "lite_translator_int_carry_excl.inc", "-")
            pair32 = between(after, "if (args.size == 2) {", "} else if (args.size == 3) {")
            pair64 = between(after, "} else if (args.size == 3) {", "// endregion")
            # Besides its own temps an instruction may hold a spilled base and the TBI'd base;
            # GetReg could add a temp per spilled Rt and Rt2, so the store does not call it.
            for block, own in ((pair32, 1), (pair64, 3)):
                self.assertEqual(sum("AllocTempReg()" in line for line in block), own, version)
                self.assertFalse(any("GetReg(" in line for line in block), version)
                self.assertLessEqual(own + 2, RESERVED_TEMPS)
            # The code it replaces took five temps for the 64-bit pair, plus two more for a
            # spilled Rt and Rt2: past the reserve, so the region failed under pressure.
            old64 = between(before, "} else if (args.size == 3) {", "as_.Movq(base_save, base);")
            self.assertEqual(sum("AllocTempReg()" in line for line in old64), 5)
            self.assertGreater(5 + 2 + 2, RESERVED_TEMPS)

    def test_fr25_every_tier_keys_the_exclusive_monitor_on_the_untagged_address(self):
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[
                (digitalis_lock.TRANSLATOR_PATH, MONITOR_PATCH)]
            added = file_lines(patch, "interpreter.h", "+")
            removed = file_lines(patch, "interpreter.h", "-")
            self.assertTrue(any("monitor_addr = ApplyTbi(base);" in line for line in added))
            self.assertEqual(sum("reservation_address = base;" in line for line in removed), 3)
            self.assertEqual(sum("reservation_address == base)" in line for line in removed), 3)
            self.assertFalse(any("reservation_address = base;" in line for line in added))
        # A Scudo-tagged heap pointer: the lite translator's key and the interpreter's agree
        # now, and did not before, so the store after a translated load always failed.
        pointer = 0x0200_7B09_2E0C_1380
        lite_key = apply_tbi(pointer)  # LiteTranslator::LoadStoreExclusive keys on ApplyTbi(base)
        interpreter_key_before, interpreter_key_after = pointer, apply_tbi(pointer)
        self.assertNotEqual(lite_key, interpreter_key_before)
        self.assertEqual(lite_key, interpreter_key_after)

    def test_fr25_the_interpreter_hands_untranslated_code_back_to_dispatch(self):
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[(digitalis_lock.TRANSLATOR_PATH, BATCH_PATCH)]
            removed = "\n".join(file_lines(patch, "interpreter-main.cc", "-"))
            added = "\n".join(file_lines(patch, "interpreter-main.cc", "+"))
            self.assertIn("code != kEntryNotTranslated", removed)
            self.assertIn("if (code != kEntryInterpret && code != kEntryTranslating) {", added)
            tests = "\n".join(file_lines(patch, "exec_tests.cc", "+"))
            self.assertIn("Fr25InterpretBatchStopsAtUntranslatedCode", tests)
            self.assertIn("Fr25InterpretBatchRunsOnThroughInterpretedEntries", tests)

    def test_fr25_the_dispatch_watchdog_writes_to_the_trace_only(self):
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[
                (digitalis_lock.TRANSLATOR_PATH, DISPATCH_LOG_PATCH)]
            removed = "\n".join(file_lines(patch, "translator_x86_64.cc", "-"))
            added = "\n".join(file_lines(patch, "translator_x86_64.cc", "+"))
            self.assertIn('TRACE_AND_ALOGD("berberis: dispatch#', removed)
            self.assertIn('TRACE("berberis: dispatch#', added)
            self.assertNotIn("ALOG", added)

    def test_fr25_a_block_split_moves_every_address_at_the_split_point(self):
        for version in self.lock["versions"]:
            patch = project_patches(version["android"])[(digitalis_lock.TRANSLATOR_PATH, SPLIT_PATCH)]
            # Only lines are added: the walk up from the address stays, and the walk down
            # over the addresses that share its position comes before it.
            self.assertEqual(file_lines(patch, "arm64/frontend.cc", "-"), [], version["android"])
            after = file_side(patch, "arm64/frontend.cc", "+")
            walk_down = between(after, "auto map_it = branch_targets_.find(addr);",
                                "while (map_it != branch_targets_.end() && map_it->second.first == old_bb) {")
            body = "\n".join(walk_down)
            self.assertIn("const auto split_position = map_it->second.second;", body)
            self.assertIn("while (map_it != branch_targets_.begin()) {", body)
            self.assertIn("below_it->second.first != old_bb || below_it->second.second != split_position",
                          body)
            # The fix is the bookkeeping itself: nothing that gives up on the region.
            for word in ("success_ = false", "Undefined(", "alarm(", "max_"):
                self.assertNotIn(word, body, version["android"])
            tests = "\n".join(file_lines(patch, "arm64/frontend_tests.cc", "+"))
            for name in ("Fr25JumpsToANopAndToTheInstructionAfterItResolve",
                         "Fr25JumpsIntoARunOfNopsResolve"):
                self.assertIn(name, tests, version["android"])
            # The shape: a forward jump over the NOP and a back-edge to it.
            self.assertIn("0xd503201f", tests)
            self.assertIn("CbzX(0, 12)", tests)
            self.assertIn("CbnzX(3, -8)", tests)

    def test_fr25_the_split_model_spins_before_the_patch_and_not_after(self):
        # A model of ResolveJumps' bookkeeping for the first test's region: positions are
        # indexes into a block's instruction list, a NOP's position is the next
        # instruction's, and a split at a position the named block does not hold is the
        # splice that never returned.
        def resolve(walk_down):
            blocks = {"E": ["add", "sub", "cbnz"]}
            targets = {8: ("E", "sub"), 12: ("E", "sub"), 16: ("E", "cbnz")}  # 8 is the NOP
            for jump_target in (12, 8):  # the forward jump's block comes first
                block, insn = targets[jump_target]
                if insn not in blocks[block]:
                    return "spins"
                at = blocks[block].index(insn)
                if at == 0:
                    continue
                new = block + "'"
                blocks[new], blocks[block] = blocks[block][at:], blocks[block][:at]
                first = jump_target
                while walk_down and targets.get(first - 4) == (block, insn):
                    first -= 4
                address = first
                while address in targets and targets[address][0] == block:
                    targets[address] = (new, targets[address][1])
                    address += 4
            return "resolves"

        self.assertEqual(resolve(walk_down=False), "spins")
        self.assertEqual(resolve(walk_down=True), "resolves")

    def test_fr25_patch_texts_cite_no_planning_ids(self):
        # The patches end up in a tree outside this repository, where those IDs mean nothing.
        # (scripts/tests/no-em-dash.test.sh already checks every tracked file for em dashes.)
        planning_id = re.compile(r"\b(?:FR|NFR|PR)-\d+|\bINTENT\b|\bRESEARCH\b")
        for version in self.lock["versions"]:
            for (_, name), patch in project_patches(version["android"]).items():
                if name in (SHA512_PATCH, PROXY_LOG_PATCH):
                    continue
                text = patch.read_text(encoding="utf-8")
                header = text[:text.index("diff --git")]
                for line in [header] + patch_lines(patch, "+"):
                    self.assertIsNone(planning_id.search(line), f"{name}: {line[:80]}")


if __name__ == "__main__":
    unittest.main()
