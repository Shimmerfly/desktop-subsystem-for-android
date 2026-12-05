// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What LE Secure Connections pairing needs (Core specification Vol 3, Part H, 2.2.5 to
// 2.2.8). AES-CMAC and P-256 Diffie-Hellman come from the platform's BoringSSL (libcrypto);
// only the functions f4, f5 and f6, which the specification defines as AES-CMAC over its own
// message layouts, are written here. The controller plays a remote central that pairs with the
// stack when the host says that central's own connection is encrypted, so the stack holds a key
// of the same strength.
//
// Every value here is most significant octet first, as the specification prints it; SMP
// carries them least significant octet first, and the caller turns them around.

#pragma once

#include <array>
#include <cstddef>
#include <cstdint>

#include "aes.h"

namespace dsa::bluetooth {

using Key256 = std::array<uint8_t, 32>;
// An address as f5 and f6 take it: its type (0 public, 1 random), then its six octets.
using SmpAddress = std::array<uint8_t, 7>;

// AES-CMAC (RFC 4493) of `size` octets with `key`.
Block aesCmac(const Block& key, const uint8_t* message, size_t size);

// The confirm value function f4(U, V, X, Z).
Block smpF4(const Key256& u, const Key256& v, const Block& x, uint8_t z);

// The key generation function f5(W, N1, N2, A1, A2): the MacKey and the LTK.
void smpF5(const Key256& w, const Block& n1, const Block& n2, const SmpAddress& a1,
           const SmpAddress& a2, Block& macKey, Block& ltk);

// The check value function f6(W, N1, N2, R, IOcap, A1, A2).
Block smpF6(const Block& w, const Block& n1, const Block& n2, const Block& r,
            const std::array<uint8_t, 3>& ioCap, const SmpAddress& a1, const SmpAddress& a2);

// A new P-256 key pair from the platform's random numbers: the private key and the public
// key (x, y). False only when libcrypto cannot make one.
bool p256GenerateKey(Key256& privateKey, Key256& x, Key256& y);

// The P-256 public key (x, y) of `privateKey`. False for a key of 0 or not below the curve's
// order.
bool p256PublicKey(const Key256& privateKey, Key256& x, Key256& y);

// The P-256 Diffie-Hellman key: the x coordinate of `privateKey` times the point (x, y).
// False when the point is not on the curve, which a peer's public key must be.
bool p256SharedKey(const Key256& privateKey, const Key256& x, const Key256& y, Key256& shared);

}  // namespace dsa::bluetooth
