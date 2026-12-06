// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "aes.h"

#include <openssl/aes.h>
#include <openssl/crypto.h>
#include <openssl/rand.h>

#include <algorithm>
#include <cstdlib>

namespace dsa::bluetooth {

namespace {

Block reversed(const Block& in) {
    Block out = in;
    std::reverse(out.begin(), out.end());
    return out;
}

}  // namespace

void secureRandom(uint8_t* out, size_t size) {
    // BoringSSL aborts the process itself if the kernel cannot give random numbers; a key from
    // anything weaker must never reach the stack, so any other failure stops here too.
    if (size > 0 && RAND_bytes(out, static_cast<int>(size)) != 1) abort();
}

Block aes128(const Block& key, const Block& plain) {
    AES_KEY schedule;
    if (AES_set_encrypt_key(key.data(), 128, &schedule) != 0) abort();
    Block out{};
    AES_encrypt(plain.data(), out.data(), &schedule);
    OPENSSL_cleanse(&schedule, sizeof(schedule));
    return out;
}

Block securityE(const Block& keyLe, const Block& plainLe) {
    return reversed(aes128(reversed(keyLe), reversed(plainLe)));
}

Block smpC1(const Block& k, const Block& r, const std::array<uint8_t, 7>& preq,
            const std::array<uint8_t, 7>& pres, uint8_t iat, uint64_t ia, uint8_t rat,
            uint64_t ra) {
    // p1 = pres || preq || rat' || iat', least significant octet first.
    Block p1{};
    p1[0] = iat;
    p1[1] = rat;
    std::copy(preq.begin(), preq.end(), p1.begin() + 2);
    std::copy(pres.begin(), pres.end(), p1.begin() + 9);
    // p2 = padding || ia || ra.
    Block p2{};
    for (int i = 0; i < 6; ++i) {
        p2[i] = static_cast<uint8_t>(ra >> (8 * i));
        p2[6 + i] = static_cast<uint8_t>(ia >> (8 * i));
    }
    Block first{};
    for (int i = 0; i < 16; ++i) first[i] = static_cast<uint8_t>(r[i] ^ p1[i]);
    first = securityE(k, first);
    for (int i = 0; i < 16; ++i) first[i] = static_cast<uint8_t>(first[i] ^ p2[i]);
    return securityE(k, first);
}

}  // namespace dsa::bluetooth
