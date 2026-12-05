// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "secure_connections.h"

#include <algorithm>

namespace dsa::bluetooth {

namespace {

// ---- AES-CMAC ----

Block shiftedLeft(const Block& in) {
    Block out{};
    for (size_t i = 0; i < 16; ++i) {
        out[i] = static_cast<uint8_t>(in[i] << 1);
        if (i + 1 < 16) out[i] = static_cast<uint8_t>(out[i] | (in[i + 1] >> 7));
    }
    return out;
}

// RFC 4493, 2.3: a subkey from the one before it (or from L).
Block subkey(const Block& before) {
    Block key = shiftedLeft(before);
    if ((before[0] & 0x80) != 0) key[15] ^= 0x87;
    return key;
}

// ---- P-256 (FIPS 186-4, D.1.2.3) ----

// A number below 2^256, least significant 32 bits first.
struct Number {
    uint32_t w[8];
};

constexpr Number kPrime = {{0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0x00000000, 0x00000000, 0x00000000,
                            0x00000001, 0xFFFFFFFF}};
constexpr Number kOrder = {{0xFC632551, 0xF3B9CAC2, 0xA7179E84, 0xBCE6FAAD, 0xFFFFFFFF, 0xFFFFFFFF,
                            0x00000000, 0xFFFFFFFF}};
constexpr Number kB = {{0x27D2604B, 0x3BCE3C3E, 0xCC53B0F6, 0x651D06B0, 0x769886BC, 0xB3EBBD55,
                        0xAA3A93E7, 0x5AC635D8}};
constexpr Number kGx = {{0xD898C296, 0xF4A13945, 0x2DEB33A0, 0x77037D81, 0x63A440F2, 0xF8BCE6E5,
                         0xE12C4247, 0x6B17D1F2}};
constexpr Number kGy = {{0x37BF51F5, 0xCBB64068, 0x6B315ECE, 0x2BCE3357, 0x7C0F9E16, 0x8EE7EB4A,
                         0xFE1A7F9B, 0x4FE342E2}};

Number numberOf(const Key256& bytes) {
    Number out{};
    for (int i = 0; i < 8; ++i) {
        const int at = 28 - 4 * i;
        out.w[i] = (static_cast<uint32_t>(bytes[at]) << 24) | (static_cast<uint32_t>(bytes[at + 1]) << 16) |
                   (static_cast<uint32_t>(bytes[at + 2]) << 8) | static_cast<uint32_t>(bytes[at + 3]);
    }
    return out;
}

Key256 bytesOf(const Number& number) {
    Key256 out{};
    for (int i = 0; i < 8; ++i) {
        const int at = 28 - 4 * i;
        out[at] = static_cast<uint8_t>(number.w[i] >> 24);
        out[at + 1] = static_cast<uint8_t>(number.w[i] >> 16);
        out[at + 2] = static_cast<uint8_t>(number.w[i] >> 8);
        out[at + 3] = static_cast<uint8_t>(number.w[i]);
    }
    return out;
}

int compare(const Number& a, const Number& b) {
    for (int i = 7; i >= 0; --i) {
        if (a.w[i] != b.w[i]) return a.w[i] < b.w[i] ? -1 : 1;
    }
    return 0;
}

bool isZero(const Number& a) {
    for (uint32_t word : a.w) {
        if (word != 0) return false;
    }
    return true;
}

bool bit(const Number& a, int i) { return ((a.w[i / 32] >> (i % 32)) & 1u) != 0; }

// a + b into `out`; the carry out of the top.
uint32_t add(Number& out, const Number& a, const Number& b) {
    uint64_t carry = 0;
    for (int i = 0; i < 8; ++i) {
        const uint64_t sum = static_cast<uint64_t>(a.w[i]) + b.w[i] + carry;
        out.w[i] = static_cast<uint32_t>(sum);
        carry = sum >> 32;
    }
    return static_cast<uint32_t>(carry);
}

// a - b into `out`; the borrow out of the top.
uint32_t subtract(Number& out, const Number& a, const Number& b) {
    uint64_t borrow = 0;
    for (int i = 0; i < 8; ++i) {
        const uint64_t difference = static_cast<uint64_t>(a.w[i]) - b.w[i] - borrow;
        out.w[i] = static_cast<uint32_t>(difference);
        borrow = (difference >> 32) & 1u;
    }
    return static_cast<uint32_t>(borrow);
}

// Arithmetic modulo the prime, on numbers below it.
Number plus(const Number& a, const Number& b) {
    Number out;
    const uint32_t carry = add(out, a, b);
    if (carry != 0 || compare(out, kPrime) >= 0) subtract(out, out, kPrime);
    return out;
}

Number minus(const Number& a, const Number& b) {
    Number out;
    if (subtract(out, a, b) != 0) add(out, out, kPrime);
    return out;
}

// Doubling and adding, one bit of `b` at a time: slow beside a dedicated reduction, but a
// pairing needs two multiplications of a point, and this has nothing to get wrong.
Number times(const Number& a, const Number& b) {
    Number out{};
    for (int i = 255; i >= 0; --i) {
        out = plus(out, out);
        if (bit(b, i)) out = plus(out, a);
    }
    return out;
}

Number squared(const Number& a) { return times(a, a); }

// a^(p - 2), which is 1 / a modulo the prime.
Number inverse(const Number& a) {
    Number exponent = kPrime;
    exponent.w[0] -= 2;
    Number out{};
    out.w[0] = 1;
    for (int i = 255; i >= 0; --i) {
        out = squared(out);
        if (bit(exponent, i)) out = times(out, a);
    }
    return out;
}

// A point in Jacobian coordinates; z of 0 is the point at infinity.
struct Point {
    Number x, y, z;
};

Point doubled(const Point& p) {
    if (isZero(p.z) || isZero(p.y)) return Point{};
    // dbl-2001-b, for a curve whose a is -3.
    const Number delta = squared(p.z);
    const Number gamma = squared(p.y);
    const Number beta = times(p.x, gamma);
    Number alpha = times(minus(p.x, delta), plus(p.x, delta));
    alpha = plus(plus(alpha, alpha), alpha);
    const Number beta4 = plus(plus(beta, beta), plus(beta, beta));
    const Number beta8 = plus(beta4, beta4);
    Point out;
    out.x = minus(squared(alpha), beta8);
    out.z = minus(minus(squared(plus(p.y, p.z)), gamma), delta);
    const Number gamma2 = squared(gamma);
    const Number gamma8 = plus(plus(plus(gamma2, gamma2), plus(gamma2, gamma2)),
                               plus(plus(gamma2, gamma2), plus(gamma2, gamma2)));
    out.y = minus(times(alpha, minus(beta4, out.x)), gamma8);
    return out;
}

Point sum(const Point& p, const Point& q) {
    if (isZero(p.z)) return q;
    if (isZero(q.z)) return p;
    const Number z1z1 = squared(p.z);
    const Number z2z2 = squared(q.z);
    const Number u1 = times(p.x, z2z2);
    const Number u2 = times(q.x, z1z1);
    const Number s1 = times(times(p.y, q.z), z2z2);
    const Number s2 = times(times(q.y, p.z), z1z1);
    const Number h = minus(u2, u1);
    const Number r = minus(s2, s1);
    if (isZero(h)) return isZero(r) ? doubled(p) : Point{};
    const Number hh = squared(h);
    const Number hhh = times(h, hh);
    const Number v = times(u1, hh);
    Point out;
    out.x = minus(minus(squared(r), hhh), plus(v, v));
    out.y = minus(times(r, minus(v, out.x)), times(s1, hhh));
    out.z = times(times(p.z, q.z), h);
    return out;
}

Point multiplied(const Number& k, const Number& x, const Number& y) {
    Point base{x, y, Number{}};
    base.z.w[0] = 1;
    Point out{};
    for (int i = 255; i >= 0; --i) {
        out = doubled(out);
        if (bit(k, i)) out = sum(out, base);
    }
    return out;
}

bool affine(const Point& p, Number& x, Number& y) {
    if (isZero(p.z)) return false;
    const Number zi = inverse(p.z);
    const Number zi2 = squared(zi);
    x = times(p.x, zi2);
    y = times(times(p.y, zi2), zi);
    return true;
}

bool onCurve(const Number& x, const Number& y) {
    if (compare(x, kPrime) >= 0 || compare(y, kPrime) >= 0) return false;
    Number right = times(squared(x), x);
    right = minus(right, plus(plus(x, x), x));
    right = plus(right, kB);
    return compare(squared(y), right) == 0;
}

bool validPrivate(const Number& k) { return !isZero(k) && compare(k, kOrder) < 0; }

}  // namespace

Block aesCmac(const Block& key, const uint8_t* message, size_t size) {
    const Block l = aes128(key, Block{});
    const Block k1 = subkey(l);
    const Block k2 = subkey(k1);
    size_t blocks = (size + 15) / 16;
    const bool whole = blocks > 0 && size % 16 == 0;
    if (blocks == 0) blocks = 1;
    Block x{};
    for (size_t b = 0; b + 1 < blocks; ++b) {
        for (size_t i = 0; i < 16; ++i) x[i] = static_cast<uint8_t>(x[i] ^ message[b * 16 + i]);
        x = aes128(key, x);
    }
    const size_t at = (blocks - 1) * 16;
    Block last{};
    if (whole) {
        for (size_t i = 0; i < 16; ++i) last[i] = static_cast<uint8_t>(message[at + i] ^ k1[i]);
    } else {
        const size_t rest = size - at;
        for (size_t i = 0; i < rest; ++i) last[i] = message[at + i];
        last[rest] = 0x80;
        for (size_t i = 0; i < 16; ++i) last[i] = static_cast<uint8_t>(last[i] ^ k2[i]);
    }
    for (size_t i = 0; i < 16; ++i) x[i] = static_cast<uint8_t>(x[i] ^ last[i]);
    return aes128(key, x);
}

Block smpF4(const Key256& u, const Key256& v, const Block& x, uint8_t z) {
    std::array<uint8_t, 65> message{};
    std::copy(u.begin(), u.end(), message.begin());
    std::copy(v.begin(), v.end(), message.begin() + 32);
    message[64] = z;
    return aesCmac(x, message.data(), message.size());
}

void smpF5(const Key256& w, const Block& n1, const Block& n2, const SmpAddress& a1,
           const SmpAddress& a2, Block& macKey, Block& ltk) {
    static const Block salt = {0x6C, 0x88, 0x83, 0x91, 0xAA, 0xF5, 0xA5, 0x38,
                               0x60, 0x37, 0x0B, 0xDB, 0x5A, 0x60, 0x83, 0xBE};
    const Block t = aesCmac(salt, w.data(), w.size());
    // Counter, keyID "btle", N1, N2, A1, A2, Length (256).
    std::array<uint8_t, 53> message{};
    message[1] = 0x62;
    message[2] = 0x74;
    message[3] = 0x6C;
    message[4] = 0x65;
    std::copy(n1.begin(), n1.end(), message.begin() + 5);
    std::copy(n2.begin(), n2.end(), message.begin() + 21);
    std::copy(a1.begin(), a1.end(), message.begin() + 37);
    std::copy(a2.begin(), a2.end(), message.begin() + 44);
    message[51] = 0x01;
    message[52] = 0x00;
    macKey = aesCmac(t, message.data(), message.size());
    message[0] = 1;
    ltk = aesCmac(t, message.data(), message.size());
}

Block smpF6(const Block& w, const Block& n1, const Block& n2, const Block& r,
            const std::array<uint8_t, 3>& ioCap, const SmpAddress& a1, const SmpAddress& a2) {
    std::array<uint8_t, 65> message{};
    std::copy(n1.begin(), n1.end(), message.begin());
    std::copy(n2.begin(), n2.end(), message.begin() + 16);
    std::copy(r.begin(), r.end(), message.begin() + 32);
    std::copy(ioCap.begin(), ioCap.end(), message.begin() + 48);
    std::copy(a1.begin(), a1.end(), message.begin() + 51);
    std::copy(a2.begin(), a2.end(), message.begin() + 58);
    return aesCmac(w, message.data(), message.size());
}

bool p256PublicKey(const Key256& privateKey, Key256& x, Key256& y) {
    const Number k = numberOf(privateKey);
    if (!validPrivate(k)) return false;
    Number ax, ay;
    if (!affine(multiplied(k, kGx, kGy), ax, ay)) return false;
    x = bytesOf(ax);
    y = bytesOf(ay);
    return true;
}

bool p256SharedKey(const Key256& privateKey, const Key256& x, const Key256& y, Key256& shared) {
    const Number k = numberOf(privateKey);
    const Number px = numberOf(x);
    const Number py = numberOf(y);
    if (!validPrivate(k) || !onCurve(px, py)) return false;
    Number sx, sy;
    if (!affine(multiplied(k, px, py), sx, sy)) return false;
    shared = bytesOf(sx);
    return true;
}

}  // namespace dsa::bluetooth
