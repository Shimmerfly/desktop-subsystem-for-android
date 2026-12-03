// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Reading and writing the little-endian fields of HCI, L2CAP and the protocols above them.

#pragma once

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace dsa::bluetooth {

using Bytes = std::vector<uint8_t>;

inline void put8(Bytes& out, uint8_t value) { out.push_back(value); }

inline void put16(Bytes& out, uint16_t value) {
    out.push_back(static_cast<uint8_t>(value));
    out.push_back(static_cast<uint8_t>(value >> 8));
}

inline void put24(Bytes& out, uint32_t value) {
    for (int i = 0; i < 3; ++i) out.push_back(static_cast<uint8_t>(value >> (8 * i)));
}

inline void put32(Bytes& out, uint32_t value) {
    for (int i = 0; i < 4; ++i) out.push_back(static_cast<uint8_t>(value >> (8 * i)));
}

inline void put64(Bytes& out, uint64_t value) {
    for (int i = 0; i < 8; ++i) out.push_back(static_cast<uint8_t>(value >> (8 * i)));
}

inline void putBytes(Bytes& out, const uint8_t* data, size_t size) {
    out.insert(out.end(), data, data + size);
}

inline void putBytes(Bytes& out, const Bytes& data) { out.insert(out.end(), data.begin(), data.end()); }

// A Bluetooth address on the wire: six octets, least significant first. In messages it is a
// 48-bit value with the first printed octet most significant.
inline void putAddress(Bytes& out, uint64_t address) {
    for (int i = 0; i < 6; ++i) out.push_back(static_cast<uint8_t>(address >> (8 * i)));
}

// A cursor over received bytes. Reading past the end gives zeros and marks it short, so a
// truncated packet is one check at the end instead of one per field.
class Reader {
   public:
    Reader(const uint8_t* data, size_t size) : mData(data), mSize(size) {}
    explicit Reader(const Bytes& data) : mData(data.data()), mSize(data.size()) {}

    uint8_t u8() { return mPos + 1 <= mSize ? mData[mPos++] : fail(1); }
    uint16_t u16() {
        const uint16_t low = u8();
        return static_cast<uint16_t>(low | (u8() << 8));
    }
    uint32_t u24() {
        uint32_t value = 0;
        for (int i = 0; i < 3; ++i) value |= static_cast<uint32_t>(u8()) << (8 * i);
        return value;
    }
    uint32_t u32() {
        uint32_t value = 0;
        for (int i = 0; i < 4; ++i) value |= static_cast<uint32_t>(u8()) << (8 * i);
        return value;
    }
    uint64_t address() {
        uint64_t value = 0;
        for (int i = 0; i < 6; ++i) value |= static_cast<uint64_t>(u8()) << (8 * i);
        return value;
    }
    Bytes bytes(size_t count) {
        if (mPos + count > mSize) {
            mShort = true;
            mPos = mSize;
            return Bytes(count, 0);
        }
        Bytes out(mData + mPos, mData + mPos + count);
        mPos += count;
        return out;
    }
    Bytes rest() { return bytes(remaining()); }
    void skip(size_t count) { bytes(count); }

    size_t remaining() const { return mSize - mPos; }
    // Whether a read went past the end.
    bool isShort() const { return mShort; }

   private:
    uint8_t fail(size_t) {
        mShort = true;
        mPos = mSize;
        return 0;
    }

    const uint8_t* mData;
    size_t mSize;
    size_t mPos = 0;
    bool mShort = false;
};

// An address as it is printed, for the logs.
inline std::string addressText(uint64_t address) {
    static const char* hex = "0123456789ABCDEF";
    std::string text;
    for (int i = 5; i >= 0; --i) {
        const uint8_t octet = static_cast<uint8_t>(address >> (8 * i));
        text += hex[octet >> 4];
        text += hex[octet & 0x0F];
        if (i > 0) text += ':';
    }
    return text;
}

}  // namespace dsa::bluetooth
