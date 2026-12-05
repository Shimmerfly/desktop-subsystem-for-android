// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The remote device's side of each connection: what a headset, a sensor or a serial adapter
// would answer Android's stack, made from what the host found on the real device. L2CAP
// signalling opens the channels the stack asks for (SDP and RFCOMM over BR/EDR; ATT, SMP and
// LE signalling over LE); ATT answers from the device's GATT database and reads, writes and
// subscribes on the host; SMP plays the responder of LE legacy pairing once the host paired;
// SDP answers from the device's RFCOMM services; RFCOMM carries each channel's bytes to an
// RFCOMM connection on the host.

#include <algorithm>
#include <random>

#include "controller.h"

namespace dsa::bluetooth {

namespace {

// Fixed L2CAP channels.
constexpr uint16_t kSignallingCid = 0x0001;
constexpr uint16_t kAttCid = 0x0004;
constexpr uint16_t kLeSignallingCid = 0x0005;
constexpr uint16_t kSmpCid = 0x0006;

// L2CAP signalling codes.
constexpr uint8_t kCommandReject = 0x01;
constexpr uint8_t kConnectionRequest = 0x02;
constexpr uint8_t kConnectionResponse = 0x03;
constexpr uint8_t kConfigureRequest = 0x04;
constexpr uint8_t kConfigureResponse = 0x05;
constexpr uint8_t kDisconnectionRequest = 0x06;
constexpr uint8_t kDisconnectionResponse = 0x07;
constexpr uint8_t kEchoRequest = 0x08;
constexpr uint8_t kEchoResponse = 0x09;
constexpr uint8_t kInformationRequest = 0x0A;
constexpr uint8_t kInformationResponse = 0x0B;
constexpr uint8_t kLeCreditConnectionRequest = 0x14;
constexpr uint8_t kLeCreditConnectionResponse = 0x15;
constexpr uint8_t kCreditConnectionRequest = 0x17;
constexpr uint8_t kCreditConnectionResponse = 0x18;

constexpr uint16_t kSdpPsm = 0x0001;
constexpr uint16_t kRfcommPsm = 0x0003;
// What this side takes in one L2CAP frame on the channels it opens.
constexpr uint16_t kOurMtu = 1017;

// ATT opcodes.
constexpr uint8_t kAttError = 0x01;
constexpr uint8_t kAttMtuRequest = 0x02;
constexpr uint8_t kAttMtuResponse = 0x03;
constexpr uint8_t kAttFindInformation = 0x04;
constexpr uint8_t kAttFindByTypeValue = 0x06;
constexpr uint8_t kAttReadByType = 0x08;
constexpr uint8_t kAttRead = 0x0A;
constexpr uint8_t kAttReadBlob = 0x0C;
constexpr uint8_t kAttReadByGroupType = 0x10;
constexpr uint8_t kAttWrite = 0x12;
constexpr uint8_t kAttPrepareWrite = 0x16;
constexpr uint8_t kAttExecuteWrite = 0x18;
constexpr uint8_t kAttNotification = 0x1B;
constexpr uint8_t kAttIndication = 0x1D;
constexpr uint8_t kAttConfirmation = 0x1E;
constexpr uint8_t kAttWriteCommand = 0x52;
constexpr uint8_t kAttSignedWriteCommand = 0xD2;
constexpr uint16_t kServerMtu = 517;

// ATT errors.
constexpr uint8_t kInvalidHandle = 0x01;
constexpr uint8_t kWriteNotPermitted = 0x03;
constexpr uint8_t kInvalidPdu = 0x04;
constexpr uint8_t kRequestNotSupported = 0x06;
constexpr uint8_t kInvalidOffset = 0x07;
constexpr uint8_t kAttributeNotFound = 0x0A;
constexpr uint8_t kUnlikelyError = 0x0E;
constexpr uint8_t kUnsupportedGroupType = 0x10;

// GATT declarations.
constexpr uint16_t kPrimaryService = 0x2800;
constexpr uint16_t kSecondaryService = 0x2801;
constexpr uint16_t kInclude = 0x2802;
constexpr uint16_t kCharacteristic = 0x2803;

// SMP codes.
constexpr uint8_t kPairingRequest = 0x01;
constexpr uint8_t kPairingResponse = 0x02;
constexpr uint8_t kPairingConfirm = 0x03;
constexpr uint8_t kPairingRandom = 0x04;
constexpr uint8_t kPairingFailed = 0x05;
constexpr uint8_t kEncryptionInformation = 0x06;
constexpr uint8_t kCentralIdentification = 0x07;
constexpr uint8_t kUnspecifiedReason = 0x08;

// SDP.
constexpr uint8_t kSdpError = 0x01;
constexpr uint8_t kSdpSearch = 0x02;
constexpr uint8_t kSdpSearchResponse = 0x03;
constexpr uint8_t kSdpAttribute = 0x04;
constexpr uint8_t kSdpAttributeResponse = 0x05;
constexpr uint8_t kSdpSearchAttribute = 0x06;
constexpr uint8_t kSdpSearchAttributeResponse = 0x07;
constexpr uint32_t kFirstRecord = 0x00010000;

// RFCOMM frame types (with the poll/final bit where the frame carries it).
constexpr uint8_t kSabm = 0x2F;
constexpr uint8_t kUa = 0x63;
constexpr uint8_t kDm = 0x0F;
constexpr uint8_t kDisc = 0x43;
constexpr uint8_t kUih = 0xEF;
constexpr uint8_t kPollFinal = 0x10;
// Multiplexer commands, by type.
constexpr uint8_t kMuxPn = 0x20;
constexpr uint8_t kMuxMsc = 0x38;
constexpr uint8_t kMuxRpn = 0x24;
constexpr uint8_t kMuxRls = 0x14;
constexpr uint8_t kMuxTest = 0x08;
constexpr uint8_t kMuxFcOn = 0x28;
constexpr uint8_t kMuxFcOff = 0x18;
constexpr uint8_t kMuxNsc = 0x04;
// The credits the device gives the stack at a time.
constexpr int kCredits = 7;

const Bytes kBaseUuid = {0xFB, 0x34, 0x9B, 0x5F, 0x80, 0x00, 0x00, 0x80,
                         0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00};

// A UUID of the Bluetooth base from its 16-bit value, least significant octet first.
Bytes uuidOf(uint16_t value) {
    Bytes uuid = kBaseUuid;
    uuid[12] = static_cast<uint8_t>(value);
    uuid[13] = static_cast<uint8_t>(value >> 8);
    return uuid;
}

// The 16-bit value of a UUID on the Bluetooth base, or none.
std::optional<uint16_t> shortOf(const Bytes& uuid) {
    if (uuid.size() != 16) return std::nullopt;
    for (int i = 0; i < 16; ++i) {
        if (i == 12 || i == 13) continue;
        if (uuid[i] != kBaseUuid[i]) return std::nullopt;
    }
    if (uuid[14] != 0 || uuid[15] != 0) return std::nullopt;
    return static_cast<uint16_t>(uuid[12] | (uuid[13] << 8));
}

// A UUID as ATT carries it: 2 octets when it can, 16 otherwise.
Bytes attUuid(const Bytes& uuid) {
    if (auto value = shortOf(uuid)) {
        Bytes out;
        put16(out, *value);
        return out;
    }
    return uuid;
}

// A UUID of a request: 2 or 16 octets, least significant first, as 16.
std::optional<Bytes> requestUuid(const Bytes& raw) {
    if (raw.size() == 2) return uuidOf(static_cast<uint16_t>(raw[0] | (raw[1] << 8)));
    if (raw.size() == 16) return raw;
    return std::nullopt;
}

// SDP data elements, big-endian.
void sdpHeader(Bytes& out, uint8_t type, size_t size) {
    if (size < 0x100) {
        out.push_back(static_cast<uint8_t>((type << 3) | 5));
        out.push_back(static_cast<uint8_t>(size));
    } else {
        out.push_back(static_cast<uint8_t>((type << 3) | 6));
        out.push_back(static_cast<uint8_t>(size >> 8));
        out.push_back(static_cast<uint8_t>(size));
    }
}

Bytes sdpSequence(const Bytes& content) {
    Bytes out;
    sdpHeader(out, 6, content.size());
    putBytes(out, content);
    return out;
}

Bytes sdpUint16(uint16_t value) { return {0x09, static_cast<uint8_t>(value >> 8), static_cast<uint8_t>(value)}; }

Bytes sdpUint8(uint8_t value) { return {0x08, value}; }

Bytes sdpUint32(uint32_t value) {
    return {0x0A, static_cast<uint8_t>(value >> 24), static_cast<uint8_t>(value >> 16),
            static_cast<uint8_t>(value >> 8), static_cast<uint8_t>(value)};
}

// A UUID as an SDP data element, from one least significant octet first.
Bytes sdpUuid(const Bytes& uuid) {
    if (auto value = shortOf(uuid)) {
        return {0x19, static_cast<uint8_t>(*value >> 8), static_cast<uint8_t>(*value)};
    }
    Bytes out{0x1C};
    out.insert(out.end(), uuid.rbegin(), uuid.rend());
    return out;
}

Bytes sdpText(const std::string& text) {
    Bytes out;
    sdpHeader(out, 4, text.size());
    out.insert(out.end(), text.begin(), text.end());
    return out;
}

// Reads one SDP data element's header: its type and the size of its value.
bool sdpRead(Reader& in, uint8_t& type, size_t& size) {
    const uint8_t header = in.u8();
    type = header >> 3;
    const uint8_t index = header & 7;
    if (type == 0) {
        size = 0;
    } else if (index <= 4) {
        size = static_cast<size_t>(1) << index;
    } else if (index == 5) {
        size = in.u8();
    } else if (index == 6) {
        size = static_cast<size_t>(in.u8()) << 8;
        size |= in.u8();
    } else {
        size = 0;
        for (int i = 0; i < 4; ++i) size = (size << 8) | in.u8();
    }
    return !in.isShort();
}

// The UUIDs of an SDP search pattern, each as 16 octets least significant first.
std::vector<Bytes> sdpPattern(Reader& in) {
    std::vector<Bytes> uuids;
    uint8_t type = 0;
    size_t size = 0;
    if (!sdpRead(in, type, size) || type != 6) return uuids;
    Bytes list = in.bytes(size);
    Reader items(list);
    while (items.remaining() > 0 && !items.isShort()) {
        if (!sdpRead(items, type, size) || type != 3) break;
        Bytes raw = items.bytes(size);
        if (size == 2) {
            uuids.push_back(uuidOf(static_cast<uint16_t>((raw[0] << 8) | raw[1])));
        } else if (size == 4) {
            uuids.push_back(uuidOf(static_cast<uint16_t>((raw[2] << 8) | raw[3])));
        } else if (size == 16) {
            uuids.push_back(Bytes(raw.rbegin(), raw.rend()));
        }
    }
    return uuids;
}

// The attribute ranges of an SDP attribute ID list.
std::vector<std::pair<uint16_t, uint16_t>> sdpRanges(Reader& in) {
    std::vector<std::pair<uint16_t, uint16_t>> ranges;
    uint8_t type = 0;
    size_t size = 0;
    if (!sdpRead(in, type, size) || type != 6) return ranges;
    Bytes list = in.bytes(size);
    Reader items(list);
    while (items.remaining() > 0 && !items.isShort()) {
        if (!sdpRead(items, type, size) || type != 1) break;
        Bytes raw = items.bytes(size);
        if (size == 2) {
            const uint16_t id = static_cast<uint16_t>((raw[0] << 8) | raw[1]);
            ranges.push_back({id, id});
        } else if (size == 4) {
            ranges.push_back({static_cast<uint16_t>((raw[0] << 8) | raw[1]),
                              static_cast<uint16_t>((raw[2] << 8) | raw[3])});
        }
    }
    return ranges;
}

// A big-endian 16-bit value, as SDP carries them; the two octets read in order.
uint16_t be16(Reader& in) {
    const uint16_t high = in.u8();
    const uint16_t low = in.u8();
    return static_cast<uint16_t>((high << 8) | low);
}

// The CRC of an RFCOMM frame's header (3GPP TS 07.10).
uint8_t fcs(const uint8_t* data, size_t size) {
    static uint8_t table[256];
    static bool made = false;
    if (!made) {
        for (int i = 0; i < 256; ++i) {
            uint8_t crc = static_cast<uint8_t>(i);
            for (int bit = 0; bit < 8; ++bit) crc = (crc & 1) ? static_cast<uint8_t>((crc >> 1) ^ 0xE0) : static_cast<uint8_t>(crc >> 1);
            table[i] = crc;
        }
        made = true;
    }
    uint8_t crc = 0xFF;
    for (size_t i = 0; i < size; ++i) crc = table[crc ^ data[i]];
    return static_cast<uint8_t>(0xFF - crc);
}

Block randomBlock() {
    static std::mt19937_64 engine{std::random_device{}()};
    Block block;
    for (auto& byte : block) byte = static_cast<uint8_t>(engine());
    return block;
}

}  // namespace

// ---- L2CAP ----

void Controller::l2capFrame(Link& link, const Bytes& frame, int64_t nowMs) {
    Reader in(frame);
    const uint16_t length = in.u16();
    const uint16_t cid = in.u16();
    const Bytes payload = in.bytes(length);
    if (in.isShort()) return;
    if (!link.le && cid == kSignallingCid) {
        Reader commands(payload);
        while (commands.remaining() >= 4) signalling(link, commands);
        return;
    }
    if (link.le) {
        if (cid == kAttCid) {
            att(link, payload, nowMs);
        } else if (cid == kSmpCid) {
            // Where this side plays a remote central, it is the one that pairs
            // (peripheral.cpp).
            if (link.peripheral) {
                centralSmp(link, payload, nowMs);
            } else {
                smp(link, payload, nowMs);
            }
        } else if (cid == kLeSignallingCid) {
            Reader commands(payload);
            leSignalling(link, commands);
        }
        return;
    }
    auto channel = link.channels.find(cid);
    if (channel == link.channels.end()) return;
    if (channel->second.psm == kSdpPsm) {
        sdp(link, channel->second, payload);
    } else if (channel->second.psm == kRfcommPsm) {
        rfcomm(link, channel->second, payload, nowMs);
    }
}

void Controller::signalling(Link& link, Reader& in) {
    const uint8_t code = in.u8();
    const uint8_t id = in.u8();
    const uint16_t length = in.u16();
    Bytes data = in.bytes(length);
    if (in.isShort()) return;
    Reader body(data);
    auto reply = [&](uint8_t replyCode, const Bytes& content) {
        Bytes out{replyCode, id};
        put16(out, static_cast<uint16_t>(content.size()));
        putBytes(out, content);
        sendL2cap(link, kSignallingCid, out);
    };
    switch (code) {
        case kConnectionRequest: {
            const uint16_t psm = body.u16();
            const uint16_t source = body.u16();
            Bytes out;
            if (psm != kSdpPsm && psm != kRfcommPsm) {
                // Every other protocol (A2DP's AVDTP, AVRCP, HID) stays with the host.
                put16(out, 0);
                put16(out, source);
                put16(out, 0x0002);  // the PSM is not supported
                put16(out, 0);
                reply(kConnectionResponse, out);
                return;
            }
            const uint16_t local = link.nextCid++;
            Channel& channel = link.channels[local];
            channel.localCid = local;
            channel.remoteCid = source;
            channel.psm = psm;
            put16(out, local);
            put16(out, source);
            put16(out, 0);
            put16(out, 0);
            reply(kConnectionResponse, out);
            // This side's configuration: its MTU.
            Bytes config;
            put16(config, source);
            put16(config, 0);
            put8(config, 0x01);
            put8(config, 2);
            put16(config, kOurMtu);
            Bytes request{kConfigureRequest, static_cast<uint8_t>(id + 0x80)};
            put16(request, static_cast<uint16_t>(config.size()));
            putBytes(request, config);
            sendL2cap(link, kSignallingCid, request);
            return;
        }
        case kConfigureRequest: {
            const uint16_t local = body.u16();
            body.u16();  // flags
            auto channel = link.channels.find(local);
            Bytes out;
            put16(out, channel == link.channels.end() ? 0 : channel->second.remoteCid);
            put16(out, 0);
            put16(out, 0);  // success
            if (channel != link.channels.end()) {
                while (body.remaining() >= 2) {
                    const uint8_t type = body.u8();
                    const uint8_t size = body.u8();
                    Bytes value = body.bytes(size);
                    if ((type & 0x7F) == 0x01 && size == 2) {
                        channel->second.remoteMtu = static_cast<uint16_t>(value[0] | (value[1] << 8));
                    }
                }
                channel->second.configured = true;
            }
            reply(kConfigureResponse, out);
            return;
        }
        case kConfigureResponse:
            return;
        case kDisconnectionRequest: {
            const uint16_t local = body.u16();
            const uint16_t remote = body.u16();
            auto channel = link.channels.find(local);
            if (channel != link.channels.end()) {
                if (channel->second.psm == kRfcommPsm) {
                    std::vector<uint8_t> dlcis;
                    for (const auto& [dlci, dlc] : link.dlcs) dlcis.push_back(dlci);
                    for (uint8_t dlci : dlcis) closeDlc(link, dlci, true);
                    link.rfcommOpen = false;
                    link.rfcommCid = 0;
                }
                link.channels.erase(channel);
            }
            Bytes out;
            put16(out, local);
            put16(out, remote);
            reply(kDisconnectionResponse, out);
            return;
        }
        case kEchoRequest:
            reply(kEchoResponse, data);
            return;
        case kInformationRequest: {
            const uint16_t type = body.u16();
            Bytes out;
            put16(out, type);
            if (type == 0x0002) {
                put16(out, 0);
                put32(out, 0x00000080);  // fixed channels
            } else if (type == 0x0003) {
                put16(out, 0);
                put64(out, 0x0000000000000002ull);  // signalling only
            } else {
                put16(out, 0x0001);  // not supported
            }
            reply(kInformationResponse, out);
            return;
        }
        case kCreditConnectionRequest: {
            // Enhanced credit-based channels: none.
            body.u16();
            body.u16();
            body.u16();
            body.u16();
            Bytes out;
            put16(out, 0);
            put16(out, 0);
            put16(out, 0);
            put16(out, 0x0002);
            reply(kCreditConnectionResponse, out);
            return;
        }
        default: {
            if (code & 0x01) return;  // a response to nothing this side asked
            Bytes out;
            put16(out, 0);  // not understood
            reply(kCommandReject, out);
            return;
        }
    }
}

void Controller::leSignalling(Link& link, Reader& in) {
    const uint8_t code = in.u8();
    const uint8_t id = in.u8();
    const uint16_t length = in.u16();
    Bytes data = in.bytes(length);
    if (in.isShort()) return;
    Bytes out{0, id};
    Bytes content;
    if (code == kLeCreditConnectionRequest) {
        // L2CAP channels over LE that an app opens: the host has no way to open them.
        out[0] = kLeCreditConnectionResponse;
        put16(content, 0);
        put16(content, 23);
        put16(content, 23);
        put16(content, 0);
        put16(content, 0x0002);
    } else if (code & 0x01 || code == 0x13) {
        return;  // a response, or the answer to a parameter update this side never asks
    } else {
        out[0] = kCommandReject;
        put16(content, 0);
    }
    put16(out, static_cast<uint16_t>(content.size()));
    putBytes(out, content);
    sendL2cap(link, kLeSignallingCid, out);
}

// ---- ATT ----

const Attribute* Controller::attribute(const Link& link, uint16_t handle) const {
    for (const Attribute& attribute : link.attributes) {
        if (attribute.handle == handle) return &attribute;
    }
    return nullptr;
}

// The value of a declaration, which the device side answers itself.
Bytes Controller::declarationValue(const Link&, const Attribute& attribute) const {
    Bytes value;
    if (attribute.kind == v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC) {
        put8(value, attribute.properties);
        put16(value, attribute.valueHandle);
    }
    putBytes(value, attUuid(attribute.uuid));
    return value;
}

void Controller::attError(Link& link, uint8_t opcode, uint16_t handle, uint8_t code) {
    Bytes out{kAttError, opcode};
    put16(out, handle);
    put8(out, code);
    sendL2cap(link, kAttCid, out);
}

// The type of an attribute as ATT lists it: a declaration's, or the characteristic's or
// descriptor's own UUID.
static Bytes typeOfAttribute(const Attribute& attribute) {
    switch (attribute.kind) {
        case v1::BLUETOOTH_GATT_KIND_PRIMARY_SERVICE:
            return uuidOf(kPrimaryService);
        case v1::BLUETOOTH_GATT_KIND_SECONDARY_SERVICE:
            return uuidOf(kSecondaryService);
        case v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC:
            return uuidOf(kCharacteristic);
        default:
            return attribute.uuid;
    }
}

void Controller::att(Link& link, const Bytes& pdu, int64_t nowMs) {
    if (pdu.empty()) return;
    const uint8_t opcode = pdu[0];
    // Where this side plays a remote central, the stack's GATT server answers this side's
    // requests and notifies it: those go to the central's side (peripheral.cpp).
    if (link.peripheral) {
        if (opcode == kAttNotification || opcode == kAttIndication) {
            serverValue(link, pdu);
            return;
        }
        if ((opcode & 0x01) != 0) {
            clientAnswer(link, pdu);
            return;
        }
    }
    if (opcode == kAttConfirmation) {
        link.indicationOut = false;
        sendIndication(link);
        return;
    }
    const bool command = (opcode & 0x40) != 0;
    if (link.attBusy && !command) {
        // One request at a time; another that comes early waits.
        link.attQueue.push_back(pdu);
        return;
    }
    Reader in(pdu.data() + 1, pdu.size() - 1);
    const size_t room = static_cast<size_t>(link.attMtu);

    switch (opcode) {
        case kAttMtuRequest: {
            const uint16_t client = in.u16();
            link.attMtu = static_cast<uint16_t>(std::clamp<uint16_t>(client, 23, kServerMtu));
            Bytes out{kAttMtuResponse};
            put16(out, kServerMtu);
            sendL2cap(link, kAttCid, out);
            return;
        }
        case kAttFindInformation: {
            const uint16_t start = in.u16();
            const uint16_t end = in.u16();
            if (in.isShort() || start == 0 || start > end) {
                attError(link, opcode, start, kInvalidHandle);
                return;
            }
            // Every attribute in range, the value attribute of each characteristic right after
            // its declaration, in handle order.
            std::vector<std::pair<uint16_t, Bytes>> entries;
            for (const Attribute& attribute : link.attributes) {
                if (attribute.handle >= start && attribute.handle <= end) {
                    entries.push_back({attribute.handle, attUuid(typeOfAttribute(attribute))});
                }
                if (attribute.kind == v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC &&
                    attribute.valueHandle >= start && attribute.valueHandle <= end) {
                    entries.push_back({attribute.valueHandle, attUuid(attribute.uuid)});
                }
            }
            std::sort(entries.begin(), entries.end(),
                      [](const auto& a, const auto& b) { return a.first < b.first; });
            Bytes out{0x05, 0};
            size_t uuidSize = 0;
            for (const auto& [handle, uuid] : entries) {
                if (uuidSize == 0) uuidSize = uuid.size();
                if (uuid.size() != uuidSize || out.size() + 2 + uuid.size() > room) break;
                put16(out, handle);
                putBytes(out, uuid);
            }
            if (uuidSize == 0) {
                attError(link, opcode, start, kAttributeNotFound);
                return;
            }
            out[1] = uuidSize == 2 ? 1 : 2;
            sendL2cap(link, kAttCid, out);
            return;
        }
        case kAttFindByTypeValue: {
            const uint16_t start = in.u16();
            const uint16_t end = in.u16();
            const uint16_t type = in.u16();
            const Bytes value = in.rest();
            Bytes out{0x07};
            if (type == kPrimaryService) {
                const auto wanted = requestUuid(value);
                for (const Attribute& attribute : link.attributes) {
                    if (attribute.handle < start || attribute.handle > end ||
                        attribute.kind != v1::BLUETOOTH_GATT_KIND_PRIMARY_SERVICE) {
                        continue;
                    }
                    if (!wanted || attribute.uuid != *wanted) continue;
                    if (out.size() + 4 > room) break;
                    put16(out, attribute.handle);
                    put16(out, attribute.endHandle);
                }
            }
            if (out.size() == 1) {
                attError(link, opcode, start, kAttributeNotFound);
                return;
            }
            sendL2cap(link, kAttCid, out);
            return;
        }
        case kAttReadByGroupType: {
            const uint16_t start = in.u16();
            const uint16_t end = in.u16();
            const auto type = requestUuid(in.rest());
            if (start == 0 || start > end) {
                attError(link, opcode, start, kInvalidHandle);
                return;
            }
            if (!type || (*type != uuidOf(kPrimaryService) && *type != uuidOf(kSecondaryService))) {
                attError(link, opcode, start, kUnsupportedGroupType);
                return;
            }
            const auto kind = *type == uuidOf(kPrimaryService) ? v1::BLUETOOTH_GATT_KIND_PRIMARY_SERVICE
                                                                : v1::BLUETOOTH_GATT_KIND_SECONDARY_SERVICE;
            Bytes out{0x11, 0};
            size_t size = 0;
            for (const Attribute& attribute : link.attributes) {
                if (attribute.handle < start || attribute.handle > end || attribute.kind != kind) continue;
                const Bytes uuid = attUuid(attribute.uuid);
                if (size == 0) size = 4 + uuid.size();
                if (4 + uuid.size() != size || out.size() + size > room) break;
                put16(out, attribute.handle);
                put16(out, attribute.endHandle);
                putBytes(out, uuid);
            }
            if (size == 0) {
                attError(link, opcode, start, kAttributeNotFound);
                return;
            }
            out[1] = static_cast<uint8_t>(size);
            sendL2cap(link, kAttCid, out);
            return;
        }
        case kAttReadByType: {
            const uint16_t start = in.u16();
            const uint16_t end = in.u16();
            const auto type = requestUuid(in.rest());
            if (start == 0 || start > end) {
                attError(link, opcode, start, kInvalidHandle);
                return;
            }
            if (!type) {
                attError(link, opcode, start, kInvalidPdu);
                return;
            }
            if (*type == uuidOf(kInclude)) {
                attError(link, opcode, start, kAttributeNotFound);
                return;
            }
            if (*type == uuidOf(kCharacteristic)) {
                Bytes out{0x09, 0};
                size_t size = 0;
                for (const Attribute& attribute : link.attributes) {
                    if (attribute.handle < start || attribute.handle > end ||
                        attribute.kind != v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC) {
                        continue;
                    }
                    const Bytes value = declarationValue(link, attribute);
                    if (size == 0) size = 2 + value.size();
                    if (2 + value.size() != size || out.size() + size > room) break;
                    put16(out, attribute.handle);
                    putBytes(out, value);
                }
                if (size == 0) {
                    attError(link, opcode, start, kAttributeNotFound);
                    return;
                }
                out[1] = static_cast<uint8_t>(size);
                sendL2cap(link, kAttCid, out);
                return;
            }
            // A value by its type (the device name, say): the first in range, read on the host.
            for (const Attribute& attribute : link.attributes) {
                if (attribute.kind == v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC &&
                    attribute.valueHandle >= start && attribute.valueHandle <= end &&
                    attribute.uuid == *type) {
                    attRead(link, opcode, attribute.valueHandle, 0, nowMs);
                    return;
                }
                if (attribute.kind == v1::BLUETOOTH_GATT_KIND_DESCRIPTOR && attribute.handle >= start &&
                    attribute.handle <= end && attribute.uuid == *type) {
                    attRead(link, opcode, attribute.handle, 0, nowMs);
                    return;
                }
            }
            attError(link, opcode, start, kAttributeNotFound);
            return;
        }
        case kAttRead:
        case kAttReadBlob: {
            const uint16_t handle = in.u16();
            const uint16_t offset = opcode == kAttReadBlob ? in.u16() : 0;
            attRead(link, opcode, handle, offset, nowMs);
            return;
        }
        case kAttWrite:
        case kAttWriteCommand: {
            const uint16_t handle = in.u16();
            const Bytes value = in.rest();
            const Attribute* declared = attribute(link, handle);
            if (declared != nullptr && declared->kind != v1::BLUETOOTH_GATT_KIND_DESCRIPTOR) {
                if (!command) attError(link, opcode, handle, kWriteNotPermitted);
                return;
            }
            const Attribute* target = nullptr;
            for (const Attribute& attribute : link.attributes) {
                if (attribute.handle == handle && attribute.kind == v1::BLUETOOTH_GATT_KIND_DESCRIPTOR) target = &attribute;
                if (attribute.valueHandle == handle && attribute.kind == v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC) target = &attribute;
            }
            if (target == nullptr) {
                if (!command) attError(link, opcode, handle, kInvalidHandle);
                return;
            }
            v1::Envelope envelope;
            auto* write = envelope.mutable_bluetooth_gatt_write();
            Pending pending{Pending::Kind::Gatt, link.handle, link.address, opcode, handle, 0, 0};
            write->set_request_id(request(pending, nowMs));
            write->set_link(link.hostLink);
            write->set_handle(handle);
            write->set_value(std::string(value.begin(), value.end()));
            write->set_with_response(!command);
            toHost(envelope);
            link.readCache.erase(handle);
            if (!command) link.attBusy = true;
            return;
        }
        case kAttPrepareWrite: {
            const uint16_t handle = in.u16();
            const uint16_t offset = in.u16();
            const Bytes value = in.rest();
            if (link.prepared.size() >= 64) {
                attError(link, opcode, handle, 0x09);  // prepare queue full
                return;
            }
            Bytes prepared = link.prepared.empty() || link.prepared.back().first != handle ? Bytes() : link.prepared.back().second;
            if (offset != prepared.size()) {
                attError(link, opcode, handle, kInvalidOffset);
                return;
            }
            if (link.prepared.empty() || link.prepared.back().first != handle) {
                link.prepared.push_back({handle, value});
            } else {
                putBytes(link.prepared.back().second, value);
            }
            Bytes out{0x17};
            put16(out, handle);
            put16(out, offset);
            putBytes(out, value);
            sendL2cap(link, kAttCid, out);
            return;
        }
        case kAttExecuteWrite: {
            const bool execute = in.u8() != 0;
            auto writes = std::move(link.prepared);
            link.prepared.clear();
            if (!execute || writes.empty()) {
                sendL2cap(link, kAttCid, {0x19});
                return;
            }
            // Each long value goes to the host whole; the last answer completes the request.
            for (size_t i = 0; i < writes.size(); ++i) {
                v1::Envelope envelope;
                auto* write = envelope.mutable_bluetooth_gatt_write();
                const bool last = i + 1 == writes.size();
                Pending pending{Pending::Kind::Gatt, link.handle, link.address,
                                static_cast<uint8_t>(last ? kAttExecuteWrite : 0), writes[i].first, 0, 0};
                write->set_request_id(request(pending, nowMs));
                write->set_link(link.hostLink);
                write->set_handle(writes[i].first);
                write->set_value(std::string(writes[i].second.begin(), writes[i].second.end()));
                write->set_with_response(true);
                toHost(envelope);
            }
            link.attBusy = true;
            return;
        }
        case kAttSignedWriteCommand:
            return;
        default:
            if (!command && (opcode & 0x01) == 0) {
                attError(link, opcode, 0, kRequestNotSupported);
            }
            return;
    }
}

// Reads an attribute for a Read, Read Blob or Read By Type request: a declaration at once,
// anything else from the host (or, for the rest of a long value, from what the host read).
void Controller::attRead(Link& link, uint8_t opcode, uint16_t handle, uint16_t offset, int64_t nowMs) {
    const Attribute* declaration = attribute(link, handle);
    if (declaration != nullptr && declaration->kind != v1::BLUETOOTH_GATT_KIND_DESCRIPTOR) {
        attValue(link, opcode, handle, offset, declarationValue(link, *declaration));
        return;
    }
    bool known = declaration != nullptr;
    for (const Attribute& attribute : link.attributes) {
        if (attribute.kind == v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC && attribute.valueHandle == handle) known = true;
    }
    if (!known) {
        attError(link, opcode, handle, kInvalidHandle);
        return;
    }
    if (opcode == kAttReadBlob && offset > 0) {
        auto cached = link.readCache.find(handle);
        if (cached != link.readCache.end()) {
            attValue(link, opcode, handle, offset, cached->second);
            return;
        }
    }
    v1::Envelope envelope;
    auto* read = envelope.mutable_bluetooth_gatt_read();
    read->set_request_id(request({Pending::Kind::Gatt, link.handle, link.address, opcode, handle, offset, 0}, nowMs));
    read->set_link(link.hostLink);
    read->set_handle(handle);
    toHost(envelope);
    link.attBusy = true;
}

// Answers a read request with `value`, from `offset`.
void Controller::attValue(Link& link, uint8_t opcode, uint16_t handle, uint16_t offset, const Bytes& value) {
    if (offset > value.size()) {
        attError(link, opcode, handle, kInvalidOffset);
        return;
    }
    if (opcode == kAttReadByType) {
        const size_t room = std::min<size_t>(link.attMtu - 4u, 253);
        const size_t size = std::min(room, value.size());
        Bytes out{0x09, static_cast<uint8_t>(2 + size)};
        put16(out, handle);
        out.insert(out.end(), value.begin(), value.begin() + static_cast<ptrdiff_t>(size));
        sendL2cap(link, kAttCid, out);
        return;
    }
    const size_t room = link.attMtu - 1u;
    const size_t size = std::min(room, value.size() - offset);
    Bytes out{static_cast<uint8_t>(opcode == kAttReadBlob ? 0x0D : 0x0B)};
    out.insert(out.end(), value.begin() + offset, value.begin() + static_cast<ptrdiff_t>(offset + size));
    sendL2cap(link, kAttCid, out);
}

void Controller::attNext(Link& link, int64_t nowMs) {
    link.attBusy = false;
    while (!link.attBusy && !link.attQueue.empty()) {
        Bytes next = std::move(link.attQueue.front());
        link.attQueue.pop_front();
        att(link, next, nowMs);
    }
}

void Controller::gattResult(const v1::BluetoothGattResult& result) {
    auto pending = mPending.find(result.request_id());
    if (pending == mPending.end()) return;
    const Pending asked = pending->second;
    mPending.erase(pending);
    Link* found = link(asked.handle);
    if (found == nullptr) return;
    const bool ok = result.outcome() == v1::BLUETOOTH_OUTCOME_OK;
    const uint8_t opcode = asked.tag;
    if (opcode == kAttWriteCommand || opcode == 0) return;  // nobody waits for it
    if (!ok) {
        uint8_t code = static_cast<uint8_t>(result.att_error());
        if (code == 0) code = result.outcome() == v1::BLUETOOTH_OUTCOME_NOT_FOUND ? kInvalidHandle : kUnlikelyError;
        attError(*found, opcode, asked.attHandle, code);
    } else if (opcode == kAttWrite) {
        sendL2cap(*found, kAttCid, {0x13});
    } else if (opcode == kAttExecuteWrite) {
        sendL2cap(*found, kAttCid, {0x19});
    } else {
        const Bytes value(result.value().begin(), result.value().end());
        found->readCache[asked.attHandle] = value;
        attValue(*found, opcode, asked.attHandle, asked.offset, value);
    }
    attNext(*found, asked.sentMs);
}

void Controller::gattValue(const v1::BluetoothGattValue& value) {
    for (auto& [handle, link] : mLinks) {
        if (!link.le || link.hostLink != value.link()) continue;
        const size_t room = link.attMtu - 3u;
        const size_t size = std::min(room, value.value().size());
        Bytes out{value.indication() ? kAttIndication : kAttNotification};
        put16(out, static_cast<uint16_t>(value.handle()));
        out.insert(out.end(), value.value().begin(), value.value().begin() + static_cast<ptrdiff_t>(size));
        if (value.indication()) {
            if (link.indications.size() < 64) link.indications.push_back(out);
            sendIndication(link);
        } else {
            sendL2cap(link, kAttCid, out);
        }
        return;
    }
}

// Indications go one at a time: the next after the stack confirms the last.
void Controller::sendIndication(Link& link) {
    if (link.indicationOut || link.indications.empty()) return;
    link.indicationOut = true;
    sendL2cap(link, kAttCid, link.indications.front());
    link.indications.pop_front();
}

// ---- SMP: LE legacy pairing, the device's side ----

void Controller::smp(Link& link, const Bytes& pdu, int64_t nowMs) {
    if (pdu.empty()) return;
    auto fail = [&](uint8_t reason) {
        link.smp = Smp{};
        sendL2cap(link, kSmpCid, {kPairingFailed, reason});
    };
    switch (pdu[0]) {
        case kPairingRequest: {
            if (pdu.size() != 7) {
                fail(0x0A);  // invalid parameters
                return;
            }
            link.smp = Smp{};
            std::copy(pdu.begin(), pdu.end(), link.smp.preq.begin());
            link.smp.state = Smp::State::WaitingForHost;
            // The host pairs with the device first, with its own prompt.
            v1::Envelope envelope;
            auto* pair = envelope.mutable_bluetooth_pair();
            pair->set_request_id(request({Pending::Kind::Pair, link.handle, link.address, 1, 0, 0, 0}, nowMs));
            pair->set_address(link.address);
            pair->set_address_type(link.peerType ? v1::BLUETOOTH_ADDRESS_TYPE_RANDOM : v1::BLUETOOTH_ADDRESS_TYPE_PUBLIC);
            pair->set_transport(v1::BLUETOOTH_TRANSPORT_LE);
            toHost(envelope);
            return;
        }
        case kPairingConfirm: {
            if (link.smp.state != Smp::State::WaitingForConfirm || pdu.size() != 17) {
                fail(kUnspecifiedReason);
                return;
            }
            // "Just works": the temporary key is zero.
            link.smp.srand = randomBlock();
            const Block confirm = smpC1(Block{}, link.smp.srand, link.smp.preq, link.smp.pres,
                                        link.ownType & 1, link.ownAddress, link.peerType, link.address);
            Bytes out{kPairingConfirm};
            putBytes(out, confirm.data(), confirm.size());
            sendL2cap(link, kSmpCid, out);
            link.smp.state = Smp::State::WaitingForRandom;
            return;
        }
        case kPairingRandom: {
            if (link.smp.state != Smp::State::WaitingForRandom || pdu.size() != 17) {
                fail(kUnspecifiedReason);
                return;
            }
            Bytes out{kPairingRandom};
            putBytes(out, link.smp.srand.data(), link.smp.srand.size());
            sendL2cap(link, kSmpCid, out);
            link.smp.state = Smp::State::WaitingForEncryption;
            return;
        }
        case kPairingFailed:
            link.smp = Smp{};
            return;
        default:
            // The keys the stack distributes, and anything else: taken.
            return;
    }
}

void Controller::smpPaired(Link& link, bool ok) {
    if (link.smp.state != Smp::State::WaitingForHost) return;
    if (!ok) {
        link.smp = Smp{};
        sendL2cap(link, kSmpCid, {kPairingFailed, 0x05});  // pairing not supported
        return;
    }
    const auto& preq = link.smp.preq;
    // NoInputNoOutput, no out-of-band data, bonding without protection from a man in the
    // middle and without LE Secure Connections, 16-octet keys; the device gives its encryption
    // key and takes whatever the stack gives.
    link.smp.responderKeys = static_cast<uint8_t>(preq[6] & 0x01);
    link.smp.pres = {kPairingResponse, 0x03, 0x00, 0x01, 16, static_cast<uint8_t>(preq[5] & 0x0F),
                     link.smp.responderKeys};
    sendL2cap(link, kSmpCid, Bytes(link.smp.pres.begin(), link.smp.pres.end()));
    link.smp.state = Smp::State::WaitingForConfirm;
}

// The stack encrypted the link with the key it worked out: the device gives its keys.
void Controller::smpEncrypted(Link& link) {
    if (link.smp.state != Smp::State::WaitingForEncryption) return;
    if (link.smp.responderKeys & 0x01) {
        const Block ltk = randomBlock();
        Bytes info{kEncryptionInformation};
        putBytes(info, ltk.data(), ltk.size());
        sendL2cap(link, kSmpCid, info);
        const Block id = randomBlock();
        Bytes identification{kCentralIdentification};
        putBytes(identification, id.data(), 10);  // EDIV and Rand
        sendL2cap(link, kSmpCid, identification);
    }
    link.smp.state = Smp::State::Done;
}

// ---- SDP ----

void Controller::sdp(Link& link, Channel& channel, const Bytes& pdu) {
    Reader in(pdu);
    const uint8_t id = in.u8();
    const uint16_t transaction = be16(in);
    const uint16_t length = be16(in);
    const Bytes params = in.bytes(length);
    auto respond = [&](uint8_t code, const Bytes& content) {
        Bytes out{code, static_cast<uint8_t>(transaction >> 8), static_cast<uint8_t>(transaction)};
        out.push_back(static_cast<uint8_t>(content.size() >> 8));
        out.push_back(static_cast<uint8_t>(content.size()));
        putBytes(out, content);
        sendL2cap(link, channel.remoteCid, out);
    };
    auto error = [&](uint16_t code) { respond(kSdpError, {static_cast<uint8_t>(code >> 8), static_cast<uint8_t>(code)}); };
    if (in.isShort()) {
        error(0x0003);  // invalid syntax
        return;
    }

    // One record per service: its handle, class, protocols (when the guest may open it),
    // browse group and name.
    struct Record {
        uint32_t handle;
        std::map<uint16_t, Bytes> attributes;
        std::vector<Bytes> uuids;
    };
    std::vector<Record> records;
    for (size_t i = 0; i < link.services.size(); ++i) {
        const Service& service = link.services[i];
        Record record;
        record.handle = kFirstRecord + static_cast<uint32_t>(i);
        record.attributes[0x0000] = sdpUint32(record.handle);
        record.attributes[0x0001] = sdpSequence(sdpUuid(service.uuid));
        record.uuids.push_back(service.uuid);
        // Every service is reached over L2CAP, so a search for L2CAP finds even those the guest
        // may not open, and Android learns what the device is.
        record.uuids.push_back(uuidOf(0x0100));
        if (service.channel != 0) {
            Bytes l2cap = sdpSequence(sdpUuid(uuidOf(0x0100)));
            Bytes rfcomm = sdpUuid(uuidOf(0x0003));
            putBytes(rfcomm, sdpUint8(service.channel));
            Bytes protocols = l2cap;
            putBytes(protocols, sdpSequence(rfcomm));
            record.attributes[0x0004] = sdpSequence(protocols);
            record.uuids.push_back(uuidOf(0x0003));
        }
        record.attributes[0x0005] = sdpSequence(sdpUuid(uuidOf(0x1002)));
        record.uuids.push_back(uuidOf(0x1002));
        if (!service.name.empty()) record.attributes[0x0100] = sdpText(service.name);
        records.push_back(std::move(record));
    }
    auto matches = [](const Record& record, const std::vector<Bytes>& pattern) {
        if (pattern.empty()) return false;
        return std::all_of(pattern.begin(), pattern.end(), [&](const Bytes& uuid) {
            return std::find(record.uuids.begin(), record.uuids.end(), uuid) != record.uuids.end();
        });
    };
    auto listOf = [](const Record& record, const std::vector<std::pair<uint16_t, uint16_t>>& ranges) {
        Bytes content;
        for (const auto& [id, value] : record.attributes) {
            const bool wanted = std::any_of(ranges.begin(), ranges.end(),
                                            [id = id](const auto& range) { return id >= range.first && id <= range.second; });
            if (!wanted) continue;
            putBytes(content, sdpUint16(id));
            putBytes(content, value);
        }
        return sdpSequence(content);
    };
    // A long answer comes in parts; the continuation state is the offset of the next part.
    auto paged = [&](uint8_t code, const Bytes& whole, uint16_t maximum, Reader& rest) {
        const uint8_t state = rest.u8();
        size_t offset = 0;
        if (state == 2) offset = be16(rest);
        if (offset > whole.size()) {
            error(0x0005);  // invalid continuation state
            return;
        }
        const size_t room = std::max<size_t>(maximum, 7);
        const size_t limit = std::min<size_t>(room, channel.remoteMtu > 16 ? channel.remoteMtu - 16u : 32u);
        const size_t size = std::min(limit, whole.size() - offset);
        Bytes content{static_cast<uint8_t>(size >> 8), static_cast<uint8_t>(size)};
        content.insert(content.end(), whole.begin() + static_cast<ptrdiff_t>(offset),
                       whole.begin() + static_cast<ptrdiff_t>(offset + size));
        if (offset + size < whole.size()) {
            const size_t next = offset + size;
            content.push_back(2);
            content.push_back(static_cast<uint8_t>(next >> 8));
            content.push_back(static_cast<uint8_t>(next));
        } else {
            content.push_back(0);
        }
        respond(code, content);
    };

    Reader request(params);
    switch (id) {
        case kSdpSearch: {
            const auto pattern = sdpPattern(request);
            const uint16_t maximum = be16(request);
            Bytes handles;
            uint16_t count = 0;
            for (const Record& record : records) {
                if (!matches(record, pattern) || count >= maximum) continue;
                handles.push_back(static_cast<uint8_t>(record.handle >> 24));
                handles.push_back(static_cast<uint8_t>(record.handle >> 16));
                handles.push_back(static_cast<uint8_t>(record.handle >> 8));
                handles.push_back(static_cast<uint8_t>(record.handle));
                ++count;
            }
            Bytes content{static_cast<uint8_t>(count >> 8), static_cast<uint8_t>(count),
                          static_cast<uint8_t>(count >> 8), static_cast<uint8_t>(count)};
            putBytes(content, handles);
            content.push_back(0);
            respond(kSdpSearchResponse, content);
            return;
        }
        case kSdpAttribute: {
            uint32_t handle = 0;
            for (int i = 0; i < 4; ++i) handle = (handle << 8) | request.u8();
            const uint16_t maximum = be16(request);
            const auto ranges = sdpRanges(request);
            const auto record = std::find_if(records.begin(), records.end(),
                                             [&](const Record& r) { return r.handle == handle; });
            if (record == records.end()) {
                error(0x0002);  // invalid record handle
                return;
            }
            paged(kSdpAttributeResponse, listOf(*record, ranges), maximum, request);
            return;
        }
        case kSdpSearchAttribute: {
            const auto pattern = sdpPattern(request);
            const uint16_t maximum = be16(request);
            const auto ranges = sdpRanges(request);
            Bytes lists;
            for (const Record& record : records) {
                if (matches(record, pattern)) putBytes(lists, listOf(record, ranges));
            }
            paged(kSdpSearchAttributeResponse, sdpSequence(lists), maximum, request);
            return;
        }
        default:
            error(0x0003);
            return;
    }
}

// ---- RFCOMM ----

void Controller::rfcommSend(Link& link, uint8_t dlci, uint8_t control, bool command, const Bytes& info,
                            std::optional<uint8_t> credits) {
    auto channel = link.channels.find(link.rfcommCid);
    if (channel == link.channels.end()) return;
    // The stack started the session, so this side is the responder: its commands have C/R 0,
    // its responses C/R 1.
    const uint8_t address = static_cast<uint8_t>((dlci << 2) | (command ? 0x00 : 0x02) | 0x01);
    Bytes frame{address, control};
    if (info.size() < 128) {
        frame.push_back(static_cast<uint8_t>((info.size() << 1) | 1));
    } else {
        frame.push_back(static_cast<uint8_t>(info.size() << 1));
        frame.push_back(static_cast<uint8_t>(info.size() >> 7));
    }
    const bool uih = (control & ~kPollFinal) == kUih;
    const uint8_t check = fcs(frame.data(), uih ? 2 : frame.size());
    if (credits) frame.push_back(*credits);
    putBytes(frame, info);
    frame.push_back(check);
    sendL2cap(link, channel->second.remoteCid, frame);
}

void Controller::rfcomm(Link& link, Channel& channel, const Bytes& frame, int64_t nowMs) {
    Reader in(frame);
    const uint8_t address = in.u8();
    const uint8_t control = in.u8();
    uint8_t first = in.u8();
    size_t length = first >> 1;
    if ((first & 1) == 0) length |= static_cast<size_t>(in.u8()) << 7;
    if (in.isShort()) return;
    const uint8_t dlci = address >> 2;
    const uint8_t type = static_cast<uint8_t>(control & ~kPollFinal);
    link.rfcommCid = channel.localCid;

    if (type == kSabm) {
        if (dlci == 0) {
            link.rfcommOpen = true;
            rfcommSend(link, 0, kUa | kPollFinal, false, {});
            return;
        }
        if (!link.rfcommOpen || link.hostLink == 0) {
            rfcommSend(link, dlci, kDm | kPollFinal, false, {});
            return;
        }
        // The server channel is the DLCI without its direction bit.
        Dlc& dlc = link.dlcs[dlci];
        dlc.dlci = dlci;
        v1::Envelope envelope;
        auto* open = envelope.mutable_bluetooth_rfcomm_open();
        open->set_request_id(request({Pending::Kind::Rfcomm, link.handle, link.address, dlci, 0, 0, 0}, nowMs));
        open->set_link(link.hostLink);
        open->set_channel(dlci >> 1);
        toHost(envelope);
        return;
    }
    if (type == kDisc) {
        rfcommSend(link, dlci, kUa | kPollFinal, false, {});
        if (dlci == 0) {
            std::vector<uint8_t> dlcis;
            for (const auto& [open, dlc] : link.dlcs) dlcis.push_back(open);
            for (uint8_t open : dlcis) closeDlc(link, open, true);
            link.rfcommOpen = false;
        } else {
            closeDlc(link, dlci, true);
        }
        return;
    }
    if (type == kUa || type == kDm) {
        return;  // answers to this side's DISC
    }
    if (type != kUih) return;

    uint8_t credits = 0;
    auto found = link.dlcs.find(dlci);
    if ((control & kPollFinal) && dlci != 0 && found != link.dlcs.end() && found->second.creditFlow) {
        credits = in.u8();
    }
    Bytes info = in.bytes(length);
    if (in.isShort()) return;
    if (dlci == 0) {
        Reader mux(info);
        while (mux.remaining() >= 2) rfcommMux(link, channel, mux);
        return;
    }
    if (found == link.dlcs.end() || !found->second.open) return;
    Dlc& dlc = found->second;
    if (credits > 0) {
        dlc.theirCredits += credits;
        rfcommFlush(link, dlc);
    }
    if (info.empty()) return;
    v1::Envelope envelope;
    auto* data = envelope.mutable_bluetooth_rfcomm_data();
    data->set_stream(dlc.stream);
    data->set_data(std::string(info.begin(), info.end()));
    toHost(envelope);
    if (dlc.creditFlow && --dlc.ourCredits <= kCredits / 2) {
        // More room for the stack to send into.
        const uint8_t more = static_cast<uint8_t>(kCredits - dlc.ourCredits);
        dlc.ourCredits += more;
        rfcommSend(link, dlci, kUih | kPollFinal, true, {}, more);
    }
}

void Controller::rfcommMux(Link& link, Channel&, Reader& in) {
    const uint8_t typeByte = in.u8();
    const uint8_t first = in.u8();
    size_t length = first >> 1;
    if ((first & 1) == 0) length |= static_cast<size_t>(in.u8()) << 7;
    Bytes values = in.bytes(length);
    if (in.isShort()) return;
    const uint8_t type = typeByte >> 2;
    const bool command = (typeByte & 0x02) != 0;
    auto answer = [&](uint8_t answerType, const Bytes& content) {
        Bytes out{static_cast<uint8_t>((answerType << 2) | 0x01), static_cast<uint8_t>((content.size() << 1) | 1)};
        putBytes(out, content);
        rfcommSend(link, 0, kUih, true, out);
    };
    if (!command) return;  // answers to this side's commands
    switch (type) {
        case kMuxPn: {
            if (values.size() < 8) return;
            const uint8_t dlci = values[0] & 0x3F;
            Dlc& dlc = link.dlcs[dlci];
            dlc.dlci = dlci;
            dlc.creditFlow = (values[1] & 0xF0) == 0xF0;
            const uint16_t asked = static_cast<uint16_t>(values[4] | (values[5] << 8));
            const auto channel = link.channels.find(link.rfcommCid);
            const uint16_t mtu = channel == link.channels.end() ? 672 : channel->second.remoteMtu;
            dlc.frameSize = static_cast<uint16_t>(std::min<uint16_t>(asked ? asked : 127, mtu > 6 ? mtu - 6 : mtu));
            dlc.theirCredits = dlc.creditFlow ? (values[7] & 0x07) : 0;
            dlc.ourCredits = dlc.creditFlow ? kCredits : 0;
            Bytes out = values;
            out[1] = dlc.creditFlow ? 0xE0 : 0x00;
            out[4] = static_cast<uint8_t>(dlc.frameSize);
            out[5] = static_cast<uint8_t>(dlc.frameSize >> 8);
            out[7] = dlc.creditFlow ? kCredits : 0;
            answer(kMuxPn, out);
            return;
        }
        case kMuxMsc:
        case kMuxRpn:
        case kMuxRls:
        case kMuxTest:
            answer(type, values);
            return;
        case kMuxFcOn:
        case kMuxFcOff:
            answer(type, {});
            return;
        default:
            answer(kMuxNsc, {typeByte});
            return;
    }
}

void Controller::rfcommOpened(const v1::BluetoothRfcommOpened& opened) {
    auto pending = mPending.find(opened.request_id());
    if (pending == mPending.end()) {
        if (opened.outcome() == v1::BLUETOOTH_OUTCOME_OK) {
            v1::Envelope envelope;
            envelope.mutable_bluetooth_rfcomm_close()->set_stream(opened.stream());
            toHost(envelope);
        }
        return;
    }
    const Pending asked = pending->second;
    mPending.erase(pending);
    Link* found = link(asked.handle);
    const uint8_t dlci = asked.tag;
    const bool ok = opened.outcome() == v1::BLUETOOTH_OUTCOME_OK;
    if (found == nullptr || found->dlcs.count(dlci) == 0) {
        if (ok) {
            v1::Envelope envelope;
            envelope.mutable_bluetooth_rfcomm_close()->set_stream(opened.stream());
            toHost(envelope);
        }
        return;
    }
    if (!ok) {
        found->dlcs.erase(dlci);
        rfcommSend(*found, dlci, kDm | kPollFinal, false, {});
        return;
    }
    Dlc& dlc = found->dlcs[dlci];
    dlc.stream = opened.stream();
    dlc.open = true;
    if (dlc.ourCredits == 0 && dlc.creditFlow) dlc.ourCredits = kCredits;
    rfcommSend(*found, dlci, kUa | kPollFinal, false, {});
    // The device's modem status: ready to communicate, ready to receive, data valid.
    Bytes msc{static_cast<uint8_t>((kMuxMsc << 2) | 0x02 | 0x01), 0x05,
              static_cast<uint8_t>((dlci << 2) | 0x02 | 0x01), 0x8D};
    rfcommSend(*found, 0, kUih, true, msc);
    rfcommFlush(*found, dlc);
}

void Controller::rfcommData(const v1::BluetoothRfcommData& data) {
    for (auto& [handle, link] : mLinks) {
        for (auto& [dlci, dlc] : link.dlcs) {
            if (dlc.stream != data.stream() || !dlc.open) continue;
            const std::string& bytes = data.data();
            for (size_t at = 0; at < bytes.size(); at += dlc.frameSize) {
                const size_t size = std::min<size_t>(dlc.frameSize, bytes.size() - at);
                if (dlc.waiting.size() >= 1024) break;  // the stack stopped reading
                dlc.waiting.push_back(Bytes(bytes.begin() + static_cast<ptrdiff_t>(at),
                                            bytes.begin() + static_cast<ptrdiff_t>(at + size)));
            }
            rfcommFlush(link, dlc);
            return;
        }
    }
}

// Sends what waits, as far as the stack's credits go.
void Controller::rfcommFlush(Link& link, Dlc& dlc) {
    while (!dlc.waiting.empty() && (!dlc.creditFlow || dlc.theirCredits > 0)) {
        rfcommSend(link, dlc.dlci, kUih, true, dlc.waiting.front());
        dlc.waiting.pop_front();
        if (dlc.creditFlow) --dlc.theirCredits;
    }
}

void Controller::rfcommClosed(uint32_t stream) {
    for (auto& [handle, link] : mLinks) {
        for (auto& [dlci, dlc] : link.dlcs) {
            if (dlc.stream != stream) continue;
            const uint8_t closed = dlci;
            dlc.stream = 0;
            rfcommFlush(link, dlc);
            closeDlc(link, closed, false);
            rfcommSend(link, closed, kDisc | kPollFinal, true, {});
            return;
        }
    }
}

void Controller::closeDlc(Link& link, uint8_t dlci, bool tellHost) {
    auto found = link.dlcs.find(dlci);
    if (found == link.dlcs.end()) return;
    if (tellHost && found->second.stream != 0) {
        v1::Envelope envelope;
        envelope.mutable_bluetooth_rfcomm_close()->set_stream(found->second.stream);
        toHost(envelope);
    }
    link.dlcs.erase(found);
}

}  // namespace dsa::bluetooth
