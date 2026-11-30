"""Tests for DSA's patches to the translator (patches/), without building it: the build applies
them exactly (apply-patches.py), and the host tests the patches add run in the "Translator
build" workflow.

The SHA-512 patch is checked here as well, by meaning: the formulas it writes into the
interpreter, read back out of the patch and run in Python on the instructions' own register
layout, give FIPS 180-4's SHA-512 for every message, and the formulas it removes do not.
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


if __name__ == "__main__":
    unittest.main()
