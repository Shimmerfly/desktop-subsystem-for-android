// The ARM probe's one library, built for arm64-v8a only. NativeActivity calls
// ANativeActivity_onCreate through the native bridge, so this code runs translated. It does a
// little work in a loop, which the translator has to translate into its exec region, checks
// the translator's cryptographic instructions against known answers, and then logs a line
// the boot check waits for.
//
// The crypto checks run SHA-1, SHA-256 and SHA-512 through the ARMv8 SHA instructions,
// HMAC-SHA512 and PBKDF2-HMAC-SHA512 (SQLCipher 4's key derivation) on them, SHA-512 in plain
// integer code, and AES-256-CBC both ways through AESE/AESD/AESMC/AESIMC. The expected values
// are what an x86_64 computer's own libraries give (Python's hashlib and hmac), FIPS 180-4's
// and FIPS 197's examples, and NIST SP 800-38A's CBC-AES256 vectors. OpenSSL decides whether
// to use these instructions by running one, not by reading AT_HWCAP, so an app's bundled
// OpenSSL takes them whatever the translator reports; a wrong one makes every digest and
// every key wrong, which is how SQLCipher databases came to fail with "file is not a
// database". Each wrong answer is logged as "DSA ARM probe crypto wrong: ...", and all of
// them right as "DSA ARM probe crypto ok".
#include <android/log.h>
#include <android/native_activity.h>
#include <arm_neon.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define PROBE_TAG "DsaArmProbe"

// ---- The instructions, each in its own asm statement, so the compiler can neither leave one
// out nor replace it with other code.

static inline uint32x4_t sha1c(uint32x4_t abcd, uint32_t e, uint32x4_t wk) {
    uint32x4_t ev = vdupq_n_u32(e);
    __asm__(".arch_extension sha2\n\tsha1c %q0, %s1, %2.4s" : "+w"(abcd) : "w"(ev), "w"(wk));
    return abcd;
}

static inline uint32x4_t sha1p(uint32x4_t abcd, uint32_t e, uint32x4_t wk) {
    uint32x4_t ev = vdupq_n_u32(e);
    __asm__(".arch_extension sha2\n\tsha1p %q0, %s1, %2.4s" : "+w"(abcd) : "w"(ev), "w"(wk));
    return abcd;
}

static inline uint32x4_t sha1m(uint32x4_t abcd, uint32_t e, uint32x4_t wk) {
    uint32x4_t ev = vdupq_n_u32(e);
    __asm__(".arch_extension sha2\n\tsha1m %q0, %s1, %2.4s" : "+w"(abcd) : "w"(ev), "w"(wk));
    return abcd;
}

static inline uint32_t sha1h(uint32_t x) {
    uint32x4_t in = vdupq_n_u32(x);
    uint32x4_t out;
    __asm__(".arch_extension sha2\n\tsha1h %s0, %s1" : "=w"(out) : "w"(in));
    return vgetq_lane_u32(out, 0);
}

static inline uint32x4_t sha1su0(uint32x4_t w0, uint32x4_t w1, uint32x4_t w2) {
    __asm__(".arch_extension sha2\n\tsha1su0 %0.4s, %1.4s, %2.4s" : "+w"(w0) : "w"(w1), "w"(w2));
    return w0;
}

static inline uint32x4_t sha1su1(uint32x4_t t, uint32x4_t w3) {
    __asm__(".arch_extension sha2\n\tsha1su1 %0.4s, %1.4s" : "+w"(t) : "w"(w3));
    return t;
}

static inline uint32x4_t sha256h(uint32x4_t abcd, uint32x4_t efgh, uint32x4_t wk) {
    __asm__(".arch_extension sha2\n\tsha256h %q0, %q1, %2.4s" : "+w"(abcd) : "w"(efgh), "w"(wk));
    return abcd;
}

static inline uint32x4_t sha256h2(uint32x4_t efgh, uint32x4_t abcd, uint32x4_t wk) {
    __asm__(".arch_extension sha2\n\tsha256h2 %q0, %q1, %2.4s" : "+w"(efgh) : "w"(abcd), "w"(wk));
    return efgh;
}

static inline uint32x4_t sha256su0(uint32x4_t w0, uint32x4_t w1) {
    __asm__(".arch_extension sha2\n\tsha256su0 %0.4s, %1.4s" : "+w"(w0) : "w"(w1));
    return w0;
}

static inline uint32x4_t sha256su1(uint32x4_t t, uint32x4_t w2, uint32x4_t w3) {
    __asm__(".arch_extension sha2\n\tsha256su1 %0.4s, %1.4s, %2.4s" : "+w"(t) : "w"(w2), "w"(w3));
    return t;
}

static inline uint64x2_t sha512h(uint64x2_t d, uint64x2_t n, uint64x2_t m) {
    __asm__(".arch_extension sha3\n\tsha512h %q0, %q1, %2.2d" : "+w"(d) : "w"(n), "w"(m));
    return d;
}

static inline uint64x2_t sha512h2(uint64x2_t d, uint64x2_t n, uint64x2_t m) {
    __asm__(".arch_extension sha3\n\tsha512h2 %q0, %q1, %2.2d" : "+w"(d) : "w"(n), "w"(m));
    return d;
}

static inline uint64x2_t sha512su0(uint64x2_t d, uint64x2_t n) {
    __asm__(".arch_extension sha3\n\tsha512su0 %0.2d, %1.2d" : "+w"(d) : "w"(n));
    return d;
}

static inline uint64x2_t sha512su1(uint64x2_t d, uint64x2_t n, uint64x2_t m) {
    __asm__(".arch_extension sha3\n\tsha512su1 %0.2d, %1.2d, %2.2d" : "+w"(d) : "w"(n), "w"(m));
    return d;
}

static inline uint8x16_t aese(uint8x16_t s, uint8x16_t k) {
    __asm__(".arch_extension aes\n\taese %0.16b, %1.16b" : "+w"(s) : "w"(k));
    return s;
}

static inline uint8x16_t aesd(uint8x16_t s, uint8x16_t k) {
    __asm__(".arch_extension aes\n\taesd %0.16b, %1.16b" : "+w"(s) : "w"(k));
    return s;
}

static inline uint8x16_t aesmc(uint8x16_t s) {
    uint8x16_t r;
    __asm__(".arch_extension aes\n\taesmc %0.16b, %1.16b" : "=w"(r) : "w"(s));
    return r;
}

static inline uint8x16_t aesimc(uint8x16_t s) {
    uint8x16_t r;
    __asm__(".arch_extension aes\n\taesimc %0.16b, %1.16b" : "=w"(r) : "w"(s));
    return r;
}

// ---- The hash functions' constants (FIPS 180-4).

static const uint32_t kSha256K[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};

static const uint64_t kSha512K[80] = {
    0x428a2f98d728ae22ULL, 0x7137449123ef65cdULL, 0xb5c0fbcfec4d3b2fULL, 0xe9b5dba58189dbbcULL,
    0x3956c25bf348b538ULL, 0x59f111f1b605d019ULL, 0x923f82a4af194f9bULL, 0xab1c5ed5da6d8118ULL,
    0xd807aa98a3030242ULL, 0x12835b0145706fbeULL, 0x243185be4ee4b28cULL, 0x550c7dc3d5ffb4e2ULL,
    0x72be5d74f27b896fULL, 0x80deb1fe3b1696b1ULL, 0x9bdc06a725c71235ULL, 0xc19bf174cf692694ULL,
    0xe49b69c19ef14ad2ULL, 0xefbe4786384f25e3ULL, 0x0fc19dc68b8cd5b5ULL, 0x240ca1cc77ac9c65ULL,
    0x2de92c6f592b0275ULL, 0x4a7484aa6ea6e483ULL, 0x5cb0a9dcbd41fbd4ULL, 0x76f988da831153b5ULL,
    0x983e5152ee66dfabULL, 0xa831c66d2db43210ULL, 0xb00327c898fb213fULL, 0xbf597fc7beef0ee4ULL,
    0xc6e00bf33da88fc2ULL, 0xd5a79147930aa725ULL, 0x06ca6351e003826fULL, 0x142929670a0e6e70ULL,
    0x27b70a8546d22ffcULL, 0x2e1b21385c26c926ULL, 0x4d2c6dfc5ac42aedULL, 0x53380d139d95b3dfULL,
    0x650a73548baf63deULL, 0x766a0abb3c77b2a8ULL, 0x81c2c92e47edaee6ULL, 0x92722c851482353bULL,
    0xa2bfe8a14cf10364ULL, 0xa81a664bbc423001ULL, 0xc24b8b70d0f89791ULL, 0xc76c51a30654be30ULL,
    0xd192e819d6ef5218ULL, 0xd69906245565a910ULL, 0xf40e35855771202aULL, 0x106aa07032bbd1b8ULL,
    0x19a4c116b8d2d0c8ULL, 0x1e376c085141ab53ULL, 0x2748774cdf8eeb99ULL, 0x34b0bcb5e19b48a8ULL,
    0x391c0cb3c5c95a63ULL, 0x4ed8aa4ae3418acbULL, 0x5b9cca4f7763e373ULL, 0x682e6ff3d6b2b8a3ULL,
    0x748f82ee5defb2fcULL, 0x78a5636f43172f60ULL, 0x84c87814a1f0ab72ULL, 0x8cc702081a6439ecULL,
    0x90befffa23631e28ULL, 0xa4506cebde82bde9ULL, 0xbef9a3f7b2c67915ULL, 0xc67178f2e372532bULL,
    0xca273eceea26619cULL, 0xd186b8c721c0c207ULL, 0xeada7dd6cde0eb1eULL, 0xf57d4f7fee6ed178ULL,
    0x06f067aa72176fbaULL, 0x0a637dc5a2c898a6ULL, 0x113f9804bef90daeULL, 0x1b710b35131c471bULL,
    0x28db77f523047d84ULL, 0x32caab7b40c72493ULL, 0x3c9ebe0a15c9bebcULL, 0x431d67c49c100d4cULL,
    0x4cc5d4becb3e42b6ULL, 0x597f299cfc657e2aULL, 0x5fcb6fab3ad6faecULL, 0x6c44198c4a475817ULL,
};

static const uint32_t kSha1Iv[5] = {0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0};
static const uint32_t kSha256Iv[8] = {0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                                      0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19};
static const uint64_t kSha512Iv[8] = {
    0x6a09e667f3bcc908ULL, 0xbb67ae8584caa73bULL, 0x3c6ef372fe94f82bULL, 0xa54ff53a5f1d36f1ULL,
    0x510e527fade682d1ULL, 0x9b05688c2b3e6c1fULL, 0x1f83d9abfb41bd6bULL, 0x5be0cd19137e2179ULL,
};

// ---- One block of each hash, through the instructions in the order the Linux kernel's and
// OpenSSL's ARMv8 code uses them.

static void sha1_block_ce(void* state, const uint8_t* block) {
    static const uint32_t k[4] = {0x5a827999, 0x6ed9eba1, 0x8f1bbcdc, 0xca62c1d6};
    uint32_t* st = state;
    uint32x4_t abcd = vld1q_u32(st);
    uint32_t e = st[4];
    uint32x4_t w[4];
    for (int i = 0; i < 4; i++) {
        w[i] = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block + 16 * i)));
    }
    for (int i = 0; i < 20; i++) {
        uint32x4_t wk = vaddq_u32(w[i % 4], vdupq_n_u32(k[i / 5]));
        uint32_t e1 = sha1h(vgetq_lane_u32(abcd, 0));
        if (i < 5) {
            abcd = sha1c(abcd, e, wk);
        } else if (i < 10 || i >= 15) {
            abcd = sha1p(abcd, e, wk);
        } else {
            abcd = sha1m(abcd, e, wk);
        }
        e = e1;
        if (i < 16) {
            w[i % 4] = sha1su1(sha1su0(w[i % 4], w[(i + 1) % 4], w[(i + 2) % 4]), w[(i + 3) % 4]);
        }
    }
    vst1q_u32(st, vaddq_u32(vld1q_u32(st), abcd));
    st[4] += e;
}

static void sha256_block_ce(void* state, const uint8_t* block) {
    uint32_t* st = state;
    uint32x4_t abcd = vld1q_u32(st);
    uint32x4_t efgh = vld1q_u32(st + 4);
    uint32x4_t w[4];
    for (int i = 0; i < 4; i++) {
        w[i] = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block + 16 * i)));
    }
    for (int i = 0; i < 16; i++) {
        uint32x4_t wk = vaddq_u32(w[i % 4], vld1q_u32(kSha256K + 4 * i));
        uint32x4_t abcd0 = abcd;
        abcd = sha256h(abcd, efgh, wk);
        efgh = sha256h2(efgh, abcd0, wk);
        if (i < 12) {
            w[i % 4] = sha256su1(sha256su0(w[i % 4], w[(i + 1) % 4]), w[(i + 2) % 4], w[(i + 3) % 4]);
        }
    }
    vst1q_u32(st, vaddq_u32(vld1q_u32(st), abcd));
    vst1q_u32(st + 4, vaddq_u32(vld1q_u32(st + 4), efgh));
}

static void sha512_block_ce(void* state, const uint8_t* block) {
    uint64_t* st = state;
    uint64x2_t v[5];
    uint64x2_t msg[8];
    for (int i = 0; i < 4; i++) {
        v[i] = vld1q_u64(st + 2 * i);
    }
    v[4] = vdupq_n_u64(0);
    for (int i = 0; i < 8; i++) {
        msg[i] = vreinterpretq_u64_u8(vrev64q_u8(vld1q_u8(block + 16 * i)));
    }
    int r[5] = {0, 1, 2, 3, 4};
    for (int k = 0; k < 40; k++) {
        const int i0 = r[0], i1 = r[1], i2 = r[2], i3 = r[3], i4 = r[4];
        const int in0 = k % 8, in1 = (k + 1) % 8, in2 = (k + 7) % 8;
        const int in3 = (k + 4) % 8, in4 = (k + 5) % 8;
        uint64x2_t t5 = vaddq_u64(vld1q_u64(kSha512K + 2 * k), msg[in0]);
        uint64x2_t t6 = vextq_u64(v[i2], v[i3], 1);
        t5 = vextq_u64(t5, t5, 1);
        uint64x2_t t7 = vextq_u64(v[i1], v[i2], 1);
        v[i3] = vaddq_u64(v[i3], t5);
        uint64x2_t t25 = vdupq_n_u64(0);
        if (k < 32) {
            t25 = vextq_u64(msg[in3], msg[in4], 1);
            msg[in0] = sha512su0(msg[in0], msg[in1]);
        }
        v[i3] = sha512h(v[i3], t6, t7);
        if (k < 32) {
            msg[in0] = sha512su1(msg[in0], msg[in2], t25);
        }
        v[i4] = vaddq_u64(v[i1], v[i3]);
        v[i3] = sha512h2(v[i3], v[i1], v[i0]);
        r[0] = i3;
        r[1] = i0;
        r[2] = i4;
        r[3] = i2;
        r[4] = i1;
    }
    for (int j = 0; j < 4; j++) {
        vst1q_u64(st + 2 * j, vaddq_u64(vld1q_u64(st + 2 * j), v[r[j]]));
    }
}

// SHA-512 in plain integer code: what the translator's integer instructions make of it.
static uint64_t ror64(uint64_t x, unsigned n) { return (x >> n) | (x << (64 - n)); }

static void sha512_block_soft(void* state, const uint8_t* block) {
    uint64_t* st = state;
    uint64_t w[80];
    for (int i = 0; i < 16; i++) {
        uint64_t x = 0;
        for (int j = 0; j < 8; j++) {
            x = (x << 8) | block[8 * i + j];
        }
        w[i] = x;
    }
    for (int i = 16; i < 80; i++) {
        uint64_t s0 = ror64(w[i - 15], 1) ^ ror64(w[i - 15], 8) ^ (w[i - 15] >> 7);
        uint64_t s1 = ror64(w[i - 2], 19) ^ ror64(w[i - 2], 61) ^ (w[i - 2] >> 6);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    uint64_t a = st[0], b = st[1], c = st[2], d = st[3], e = st[4], f = st[5], g = st[6], h = st[7];
    for (int i = 0; i < 80; i++) {
        uint64_t t1 = h + (ror64(e, 14) ^ ror64(e, 18) ^ ror64(e, 41)) + ((e & f) ^ (~e & g)) +
                      kSha512K[i] + w[i];
        uint64_t t2 = (ror64(a, 28) ^ ror64(a, 34) ^ ror64(a, 39)) + ((a & b) ^ (a & c) ^ (b & c));
        h = g;
        g = f;
        f = e;
        e = d + t1;
        d = c;
        c = b;
        b = a;
        a = t1 + t2;
    }
    st[0] += a;
    st[1] += b;
    st[2] += c;
    st[3] += d;
    st[4] += e;
    st[5] += f;
    st[6] += g;
    st[7] += h;
}

// ---- Merkle-Damgard padding around a block function, and the digest as big-endian bytes.

typedef void (*BlockFn)(void* state, const uint8_t* block);

static void md_hash(BlockFn fn, void* state, size_t block_size, size_t length_size,
                    const uint8_t* data, size_t len) {
    size_t off = 0;
    for (; off + block_size <= len; off += block_size) {
        fn(state, data + off);
    }
    uint8_t tail[256];
    memset(tail, 0, sizeof(tail));
    size_t rest = len - off;
    memcpy(tail, data + off, rest);
    tail[rest] = 0x80;
    size_t total = rest + 1 + length_size <= block_size ? block_size : 2 * block_size;
    uint64_t bits = (uint64_t)len * 8;
    for (int i = 0; i < 8; i++) {
        tail[total - 1 - i] = (uint8_t)(bits >> (8 * i));
    }
    fn(state, tail);
    if (total == 2 * block_size) {
        fn(state, tail + block_size);
    }
}

static void sha1_ce(const uint8_t* data, size_t len, uint8_t out[20]) {
    uint32_t st[5];
    memcpy(st, kSha1Iv, sizeof(st));
    md_hash(sha1_block_ce, st, 64, 8, data, len);
    for (int i = 0; i < 20; i++) {
        out[i] = (uint8_t)(st[i / 4] >> (24 - 8 * (i % 4)));
    }
}

static void sha256_ce(const uint8_t* data, size_t len, uint8_t out[32]) {
    uint32_t st[8];
    memcpy(st, kSha256Iv, sizeof(st));
    md_hash(sha256_block_ce, st, 64, 8, data, len);
    for (int i = 0; i < 32; i++) {
        out[i] = (uint8_t)(st[i / 4] >> (24 - 8 * (i % 4)));
    }
}

static void sha512_with(BlockFn fn, const uint8_t* data, size_t len, uint8_t out[64]) {
    uint64_t st[8];
    memcpy(st, kSha512Iv, sizeof(st));
    md_hash(fn, st, 128, 16, data, len);
    for (int i = 0; i < 64; i++) {
        out[i] = (uint8_t)(st[i / 8] >> (56 - 8 * (i % 8)));
    }
}

// HMAC-SHA512 (RFC 2104) through the instructions, for a key of at most 128 bytes and a
// message of at most 128 bytes.
static void hmac_sha512_ce(const uint8_t* key, size_t key_len, const uint8_t* msg, size_t msg_len,
                           uint8_t out[64]) {
    uint8_t buf[128 + 128];
    uint8_t inner[64];
    for (int i = 0; i < 128; i++) {
        buf[i] = (uint8_t)(((size_t)i < key_len ? key[i] : 0) ^ 0x36);
    }
    memcpy(buf + 128, msg, msg_len);
    sha512_with(sha512_block_ce, buf, 128 + msg_len, inner);
    for (int i = 0; i < 128; i++) {
        buf[i] = (uint8_t)(((size_t)i < key_len ? key[i] : 0) ^ 0x5c);
    }
    memcpy(buf + 128, inner, 64);
    sha512_with(sha512_block_ce, buf, 128 + 64, out);
}

// PBKDF2-HMAC-SHA512 (RFC 8018) for one 64-byte block, as SQLCipher 4 derives its key.
static void pbkdf2_hmac_sha512_ce(const uint8_t* pass, size_t pass_len, const uint8_t* salt,
                                  size_t salt_len, unsigned iterations, uint8_t out[64]) {
    uint8_t first[128];
    uint8_t u[64];
    memcpy(first, salt, salt_len);
    first[salt_len] = 0;
    first[salt_len + 1] = 0;
    first[salt_len + 2] = 0;
    first[salt_len + 3] = 1;
    hmac_sha512_ce(pass, pass_len, first, salt_len + 4, u);
    memcpy(out, u, 64);
    for (unsigned n = 1; n < iterations; n++) {
        uint8_t next[64];
        hmac_sha512_ce(pass, pass_len, u, 64, next);
        memcpy(u, next, 64);
        for (int i = 0; i < 64; i++) {
            out[i] ^= u[i];
        }
    }
}

// ---- AES-256: the key schedule in plain code (FIPS 197), the rounds through the instructions.

static uint8_t g_sbox[256];

static uint8_t xtime(uint8_t a) { return (uint8_t)((a << 1) ^ ((a & 0x80) ? 0x1b : 0)); }

static uint8_t gmul(uint8_t a, uint8_t b) {
    uint8_t r = 0;
    while (b) {
        if (b & 1) {
            r ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    return r;
}

static void make_sbox(void) {
    for (int x = 0; x < 256; x++) {
        uint8_t inv = 0;
        for (int y = 1; x != 0 && y < 256; y++) {
            if (gmul((uint8_t)x, (uint8_t)y) == 1) {
                inv = (uint8_t)y;
                break;
            }
        }
        uint8_t s = inv;
        for (int i = 1; i < 5; i++) {
            s ^= (uint8_t)((inv << i) | (inv >> (8 - i)));
        }
        g_sbox[x] = (uint8_t)(s ^ 0x63);
    }
}

static void aes256_expand(const uint8_t key[32], uint8_t rk[15][16]) {
    uint8_t w[60][4];
    memcpy(w, key, 32);
    uint8_t rcon = 1;
    for (int i = 8; i < 60; i++) {
        uint8_t t[4];
        memcpy(t, w[i - 1], 4);
        if (i % 8 == 0) {
            uint8_t t0 = t[0];
            t[0] = (uint8_t)(g_sbox[t[1]] ^ rcon);
            t[1] = g_sbox[t[2]];
            t[2] = g_sbox[t[3]];
            t[3] = g_sbox[t0];
            rcon = xtime(rcon);
        } else if (i % 8 == 4) {
            for (int j = 0; j < 4; j++) {
                t[j] = g_sbox[t[j]];
            }
        }
        for (int j = 0; j < 4; j++) {
            w[i][j] = (uint8_t)(w[i - 8][j] ^ t[j]);
        }
    }
    memcpy(rk, w, 15 * 16);
}

static void aes256_cbc_encrypt(const uint8_t key[32], const uint8_t iv[16], const uint8_t* in,
                               size_t len, uint8_t* out) {
    uint8_t rk[15][16];
    aes256_expand(key, rk);
    uint8x16_t prev = vld1q_u8(iv);
    for (size_t off = 0; off + 16 <= len; off += 16) {
        uint8x16_t s = veorq_u8(vld1q_u8(in + off), prev);
        for (int i = 0; i < 13; i++) {
            s = aesmc(aese(s, vld1q_u8(rk[i])));
        }
        s = veorq_u8(aese(s, vld1q_u8(rk[13])), vld1q_u8(rk[14]));
        vst1q_u8(out + off, s);
        prev = s;
    }
}

static void aes256_cbc_decrypt(const uint8_t key[32], const uint8_t iv[16], const uint8_t* in,
                               size_t len, uint8_t* out) {
    uint8_t rk[15][16];
    aes256_expand(key, rk);
    // The equivalent inverse cipher's round keys.
    uint8x16_t dk[15];
    dk[0] = vld1q_u8(rk[14]);
    for (int i = 1; i < 14; i++) {
        dk[i] = aesimc(vld1q_u8(rk[14 - i]));
    }
    dk[14] = vld1q_u8(rk[0]);
    uint8x16_t prev = vld1q_u8(iv);
    for (size_t off = 0; off + 16 <= len; off += 16) {
        uint8x16_t c = vld1q_u8(in + off);
        uint8x16_t s = c;
        for (int i = 0; i < 13; i++) {
            s = aesimc(aesd(s, dk[i]));
        }
        s = veorq_u8(aesd(s, dk[13]), dk[14]);
        vst1q_u8(out + off, veorq_u8(s, prev));
        prev = c;
    }
}

// ---- The checks.

static int g_checks;
static int g_wrong;

static void expect(const char* what, const uint8_t* got, size_t len, const char* want_hex) {
    char hex[2 * 64 + 1];
    for (size_t i = 0; i < len && i < 64; i++) {
        snprintf(hex + 2 * i, 3, "%02x", got[i]);
    }
    hex[2 * (len < 64 ? len : 64)] = '\0';
    g_checks++;
    if (strcmp(hex, want_hex) != 0) {
        g_wrong++;
        __android_log_print(ANDROID_LOG_ERROR, PROBE_TAG,
                            "DSA ARM probe crypto wrong: %s gave %s, expected %s", what, hex, want_hex);
    }
}

static int from_hex(const char* hex, uint8_t* out, size_t len) {
    for (size_t i = 0; i < len; i++) {
        unsigned value;
        if (sscanf(hex + 2 * i, "%2x", &value) != 1) {
            return 0;
        }
        out[i] = (uint8_t)value;
    }
    return 1;
}

static void check_crypto(void) {
    static const char kAbc[] = "abc";
    // 225 bytes, so the hashes take several blocks and the padding its own.
    char lng[226];
    lng[0] = '\0';
    for (int i = 0; i < 5; i++) {
        strcat(lng, "The quick brown fox jumps over the lazy dog. ");
    }
    const uint8_t* abc = (const uint8_t*)kAbc;
    const uint8_t* lg = (const uint8_t*)lng;
    const size_t lg_len = strlen(lng);
    uint8_t out[64];

    sha1_ce(abc, 3, out);
    expect("SHA-1 (SHA1C/SHA1P/SHA1M/SHA1H/SHA1SU0/SHA1SU1) of \"abc\"", out, 20,
           "a9993e364706816aba3e25717850c26c9cd0d89d");
    sha1_ce(lg, lg_len, out);
    expect("SHA-1 (instructions) of 225 bytes", out, 20, "657466ea98e3676c698822a2a811aa9e059e2340");

    sha256_ce(abc, 3, out);
    expect("SHA-256 (SHA256H/SHA256H2/SHA256SU0/SHA256SU1) of \"abc\"", out, 32,
           "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    sha256_ce(lg, lg_len, out);
    expect("SHA-256 (instructions) of 225 bytes", out, 32,
           "8a9eeb29b20c994c4ba92ab776d1b7aa62245dae9ca6519c41ee429fba7ed106");

    sha512_with(sha512_block_soft, abc, 3, out);
    expect("SHA-512 (integer code) of \"abc\"", out, 64,
           "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a"
           "2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f");
    sha512_with(sha512_block_ce, abc, 3, out);
    expect("SHA-512 (SHA512H/SHA512H2/SHA512SU0/SHA512SU1) of \"abc\"", out, 64,
           "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a"
           "2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f");
    sha512_with(sha512_block_ce, lg, lg_len, out);
    expect("SHA-512 (instructions) of 225 bytes", out, 64,
           "8370052f3bd369402c1f03993cb3291f8235e0cac2e7858fecd40f13a5dfcbe7"
           "8e1e49b236dfcae8a61620a7e64632f38b46278742841752174d955fc100d949");

    static const char kKey[] = "key";
    static const char kFox[] = "The quick brown fox jumps over the lazy dog";
    hmac_sha512_ce((const uint8_t*)kKey, 3, (const uint8_t*)kFox, strlen(kFox), out);
    expect("HMAC-SHA512 (instructions)", out, 64,
           "b42af09057bac1e2d41708e48a902e09b5ff7f12ab428a4fe86653c73dd248fb"
           "82f948a549f7b791a5b41915ee4d1ec3935357e4e2317250d0372afa2ebeeb3a");

    static const char kPassword[] = "password";
    static const char kSalt[] = "salt";
    pbkdf2_hmac_sha512_ce((const uint8_t*)kPassword, 8, (const uint8_t*)kSalt, 4, 4096, out);
    expect("PBKDF2-HMAC-SHA512 (instructions, 4096 rounds)", out, 64,
           "d197b1b33db0143e018b12f3d1d1479e6cdebdcc97c5c0f87f6902e072f457b5"
           "143f30602641b3d55cd335988cb36b84376060ecd532e039b742a239434af2d5");

    // FIPS 197 C.3, then NIST SP 800-38A F.2.5 and F.2.6 (CBC-AES256).
    make_sbox();
    uint8_t key[32];
    uint8_t iv[16];
    uint8_t plain[64];
    uint8_t cipher[64];
    uint8_t back[64];
    for (int i = 0; i < 32; i++) {
        key[i] = (uint8_t)i;
    }
    memset(iv, 0, sizeof(iv));
    from_hex("00112233445566778899aabbccddeeff", plain, 16);
    aes256_cbc_encrypt(key, iv, plain, 16, cipher);
    expect("AES-256 (AESE/AESMC), FIPS 197", cipher, 16, "8ea2b7ca516745bfeafc49904b496089");
    if (from_hex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4", key, 32) &&
        from_hex("000102030405060708090a0b0c0d0e0f", iv, 16) &&
        from_hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51"
                 "30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
                 plain, 64)) {
        aes256_cbc_encrypt(key, iv, plain, 64, cipher);
        expect("AES-256-CBC encryption (AESE/AESMC), SP 800-38A", cipher, 64,
               "f58c4c04d6e5f1ba779eabfb5f7bfbd69cfc4e967edb808d679f777bc6702c7d"
               "39f23369a9d9bacfa530e26304231461b2eb05e2c39be9fcda6c19078c6a9d1b");
        aes256_cbc_decrypt(key, iv, cipher, 64, back);
        expect("AES-256-CBC decryption (AESD/AESIMC), SP 800-38A", back, 64,
               "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51"
               "30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710");
    }

    if (g_wrong == 0) {
        __android_log_print(ANDROID_LOG_INFO, PROBE_TAG, "DSA ARM probe crypto ok (%d checks)", g_checks);
    } else {
        __android_log_print(ANDROID_LOG_ERROR, PROBE_TAG, "DSA ARM probe crypto: %d of %d checks wrong",
                            g_wrong, g_checks);
    }
}

__attribute__((visibility("default"))) void ANativeActivity_onCreate(ANativeActivity* activity,
                                                                     void* saved_state,
                                                                     size_t saved_state_size) {
    (void)activity;
    (void)saved_state;
    (void)saved_state_size;
    volatile unsigned long sum = 0;
    for (unsigned long i = 0; i < 100000; i++) {
        sum += i * i;
    }
    // Before the line the boot check waits for, so its result is in the log by then.
    check_crypto();
    __android_log_print(ANDROID_LOG_INFO, PROBE_TAG, "DSA ARM probe ran as arm64 in process %d (%lu)",
                        (int)getpid(), (unsigned long)sum);
}
