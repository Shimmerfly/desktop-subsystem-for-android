// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "secure_connections.h"

// Only headers BoringSSL and OpenSSL both have, so the build machine's tests can link
// OpenSSL's libcrypto in place of the device's.
#include <openssl/bn.h>
#include <openssl/cmac.h>
#include <openssl/ec.h>
#include <openssl/ecdh.h>
#include <openssl/evp.h>
#include <openssl/objects.h>

#include <algorithm>
#include <cstdlib>
#include <memory>

namespace dsa::bluetooth {

namespace {

struct Free {
    void operator()(CMAC_CTX* p) const { CMAC_CTX_free(p); }
    void operator()(EC_KEY* p) const { EC_KEY_free(p); }
    void operator()(EC_POINT* p) const { EC_POINT_free(p); }
    void operator()(BIGNUM* p) const { BN_free(p); }
    void operator()(BN_CTX* p) const { BN_CTX_free(p); }
};
template <typename T>
using Owned = std::unique_ptr<T, Free>;

Owned<BIGNUM> numberOf(const Key256& bytes) {
    return Owned<BIGNUM>(BN_bin2bn(bytes.data(), static_cast<int>(bytes.size()), nullptr));
}

// The number as 32 octets, most significant first, zeros in front.
bool bytesOf(const BIGNUM* number, Key256& out) {
    if (number == nullptr) return false;
    const size_t size = static_cast<size_t>(BN_num_bytes(number));
    if (size > out.size()) return false;
    out.fill(0);
    BN_bn2bin(number, out.data() + (out.size() - size));
    return true;
}

// A P-256 key holding `privateKey`, which must be neither 0 nor at or above the curve's order.
Owned<EC_KEY> keyOf(const Key256& privateKey) {
    Owned<EC_KEY> key(EC_KEY_new_by_curve_name(NID_X9_62_prime256v1));
    Owned<BIGNUM> k = numberOf(privateKey);
    if (!key || !k || BN_is_zero(k.get()) ||
        BN_cmp(k.get(), EC_GROUP_get0_order(EC_KEY_get0_group(key.get()))) >= 0 ||
        EC_KEY_set_private_key(key.get(), k.get()) != 1) {
        return nullptr;
    }
    return key;
}

bool pointBytes(const EC_GROUP* group, const EC_POINT* point, Key256& x, Key256& y) {
    Owned<BIGNUM> bx(BN_new()), by(BN_new());
    Owned<BN_CTX> ctx(BN_CTX_new());
    return point != nullptr && bx && by && ctx &&
           EC_POINT_get_affine_coordinates_GFp(group, point, bx.get(), by.get(), ctx.get()) == 1 &&
           bytesOf(bx.get(), x) && bytesOf(by.get(), y);
}

}  // namespace

Block aesCmac(const Block& key, const uint8_t* message, size_t size) {
    Owned<CMAC_CTX> ctx(CMAC_CTX_new());
    Block out{};
    size_t length = 0;
    // These fail only when memory runs out. A wrong value would fail the pairing silently, so
    // the HAL stops instead and the stack sees its controller restart.
    if (!ctx || CMAC_Init(ctx.get(), key.data(), key.size(), EVP_aes_128_cbc(), nullptr) != 1 ||
        CMAC_Update(ctx.get(), message, size) != 1 || CMAC_Final(ctx.get(), out.data(), &length) != 1 ||
        length != out.size()) {
        abort();
    }
    return out;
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

bool p256GenerateKey(Key256& privateKey, Key256& x, Key256& y) {
    Owned<EC_KEY> key(EC_KEY_new_by_curve_name(NID_X9_62_prime256v1));
    if (!key || EC_KEY_generate_key(key.get()) != 1) return false;
    return bytesOf(EC_KEY_get0_private_key(key.get()), privateKey) &&
           pointBytes(EC_KEY_get0_group(key.get()), EC_KEY_get0_public_key(key.get()), x, y);
}

bool p256PublicKey(const Key256& privateKey, Key256& x, Key256& y) {
    Owned<EC_KEY> key = keyOf(privateKey);
    if (!key) return false;
    const EC_GROUP* group = EC_KEY_get0_group(key.get());
    Owned<EC_POINT> point(EC_POINT_new(group));
    Owned<BN_CTX> ctx(BN_CTX_new());
    return point && ctx &&
           EC_POINT_mul(group, point.get(), EC_KEY_get0_private_key(key.get()), nullptr, nullptr,
                        ctx.get()) == 1 &&
           pointBytes(group, point.get(), x, y);
}

bool p256SharedKey(const Key256& privateKey, const Key256& x, const Key256& y, Key256& shared) {
    Owned<EC_KEY> key = keyOf(privateKey);
    if (!key) return false;
    const EC_GROUP* group = EC_KEY_get0_group(key.get());
    Owned<EC_POINT> peer(EC_POINT_new(group));
    Owned<BIGNUM> px = numberOf(x), py = numberOf(y);
    Owned<BN_CTX> ctx(BN_CTX_new());
    // Setting the coordinates refuses a point off the curve; the explicit check keeps that true
    // whichever library answers.
    if (!peer || !px || !py || !ctx ||
        EC_POINT_set_affine_coordinates_GFp(group, peer.get(), px.get(), py.get(), ctx.get()) != 1 ||
        EC_POINT_is_on_curve(group, peer.get(), ctx.get()) != 1) {
        return false;
    }
    return ECDH_compute_key(shared.data(), shared.size(), peer.get(), key.get(), nullptr) ==
           static_cast<int>(shared.size());
}

}  // namespace dsa::bluetooth
