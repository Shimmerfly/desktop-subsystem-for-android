// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// AES-128 and random numbers from the platform's BoringSSL (libcrypto). The controller needs
// AES for two things: the LE Encrypt command, and the confirm value a peripheral sends in LE
// legacy pairing (the c1 function), which Android's stack checks against the random value it
// sends after. Every key, nonce and random value the controller makes comes from
// secureRandom, never from a general purpose generator.

#pragma once

#include <array>
#include <cstddef>
#include <cstdint>

namespace dsa::bluetooth {

using Block = std::array<uint8_t, 16>;

// Fills `size` octets with the platform's cryptographically secure random numbers.
void secureRandom(uint8_t* out, size_t size);

// A value of `N` octets from secureRandom.
template <size_t N>
std::array<uint8_t, N> secureRandomArray() {
    std::array<uint8_t, N> out{};
    secureRandom(out.data(), out.size());
    return out;
}

// Encrypts one block with AES-128 (FIPS-197), key and block most significant octet first.
Block aes128(const Block& key, const Block& plain);

// The Bluetooth security function e: AES-128 with the key and the data least significant
// octet first, as they travel in HCI and SMP.
Block securityE(const Block& keyLe, const Block& plainLe);

// The confirm value function c1 of LE legacy pairing (Core specification Vol 3, Part H,
// 2.2.3), all values least significant octet first. `preq` and `pres` are the pairing request
// and response as sent (7 octets, the code first); `ia` and `ra` the initiator's and the
// responder's addresses, and `iat` and `rat` their types (0 public, 1 random).
Block smpC1(const Block& k, const Block& r, const std::array<uint8_t, 7>& preq,
            const std::array<uint8_t, 7>& pres, uint8_t iat, uint64_t ia, uint8_t rat,
            uint64_t ra);

}  // namespace dsa::bluetooth
