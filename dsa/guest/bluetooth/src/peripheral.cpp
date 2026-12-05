// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The low energy peripheral role: apps advertise (BluetoothLeAdvertiser) and serve GATT
// (BluetoothGattServer) through the host's adapter.
//
// The stack drives its advertising sets with HCI commands: Android's multi-advertising
// (LE_MULTI_ADVT) while the host can advertise, or the standard single set. Each set the stack
// turns on goes to the host as it is (BluetoothAdvertise).
//
// The stack's GATT server database never crosses HCI by itself. The image's Bluetooth app
// (dsa/apps/bluetooth, DsaHostLink) hands each service to the controller as the stack adds it,
// with the stack's own handles, and names each one the stack deletes, over a vendor command
// (DSA_GATT_SERVICE) in order with everything else the stack sends. The host is given the whole
// database whenever it changes (BluetoothServe) and publishes it at once, whether or not an app
// advertises, as a phone's controller serves it to any central that connects. Nothing connects
// to the stack to learn it, so apps see only real centrals.
//
// Every request a real remote central makes of the host's published database comes back here
// (BluetoothCentralRequest) and is made of the stack over a connection of that central's own,
// so the app's BluetoothGattServerCallback names the central that asked. The stack's answer
// goes back to the host (BluetoothCentralAnswer); the stack's notifications and indications to
// that central go to the host too (BluetoothServerNotify), and an indication is confirmed to
// the stack once the host says the central has it.

#include <fcntl.h>
#include <unistd.h>

#include <algorithm>
#include <cerrno>
#include <cstdio>
#include <fstream>
#include <sstream>

#include "controller.h"
#include "hci_opcodes.h"

namespace dsa::bluetooth {

namespace {

constexpr uint8_t kSuccess = 0x00;
constexpr uint8_t kUnknownCommand = 0x01;
constexpr uint8_t kCommandDisallowed = 0x0C;
constexpr uint8_t kInvalidParameters = 0x12;
constexpr uint8_t kRemoteUserTerminated = 0x13;

constexpr uint16_t kAttCid = 0x0004;

// ATT opcodes this side sends as a client, and the stack's answers.
constexpr uint8_t kAttError = 0x01;
constexpr uint8_t kAttMtuRequest = 0x02;
constexpr uint8_t kAttMtuResponse = 0x03;
constexpr uint8_t kAttRead = 0x0A;
constexpr uint8_t kAttReadResponse = 0x0B;
constexpr uint8_t kAttReadBlob = 0x0C;
constexpr uint8_t kAttReadBlobResponse = 0x0D;
constexpr uint8_t kAttWrite = 0x12;
constexpr uint8_t kAttWriteResponse = 0x13;
constexpr uint8_t kAttPrepareWrite = 0x16;
constexpr uint8_t kAttPrepareWriteResponse = 0x17;
constexpr uint8_t kAttExecuteWrite = 0x18;
constexpr uint8_t kAttExecuteWriteResponse = 0x19;
constexpr uint8_t kAttIndication = 0x1D;
constexpr uint8_t kAttConfirmation = 0x1E;
constexpr uint8_t kAttWriteCommand = 0x52;
constexpr uint8_t kUnlikelyError = 0x0E;
constexpr uint8_t kAttributeNotFound = 0x0A;

// The largest ATT MTU a central's connection to the stack takes.
constexpr uint16_t kCentralMtu = 517;

constexpr uint16_t kClientConfiguration = 0x2902;

// DSA_GATT_SERVICE: its first octet, and the size of each element after it (type, handle,
// properties, permissions, UUID).
constexpr uint8_t kServicePart = 0x01;
constexpr uint8_t kServiceLastPart = 0x02;
constexpr uint8_t kServiceDeleted = 0x03;
constexpr size_t kServiceElementSize = 1 + 2 + 1 + 2 + 16;
// The elements' types, as Android's GattDbElement numbers them.
constexpr uint8_t kElementPrimaryService = 0;
constexpr uint8_t kElementSecondaryService = 1;
constexpr uint8_t kElementCharacteristic = 3;
constexpr uint8_t kElementDescriptor = 4;

// DSA_HOST_AUDIO: a device's profiles, and the most devices one event carries (a count, then
// 6 octets of address and one of profiles each, in 255 octets after the event's first).
constexpr uint8_t kHostAudioA2dp = 0x01;
constexpr uint8_t kHostAudioHeadset = 0x02;
constexpr size_t kMaxHostAudio = (255 - 2) / 7;
constexpr uint8_t kVendorSpecificEvent = 0xFF;

// Android's multi-advertising sub-commands.
constexpr uint8_t kMultiParameters = 0x01;
constexpr uint8_t kMultiData = 0x02;
constexpr uint8_t kMultiScanResponse = 0x03;
constexpr uint8_t kMultiRandomAddress = 0x04;
constexpr uint8_t kMultiEnable = 0x05;

// The 16-bit value of a UUID the protocol carries, or 0 when it is not on the Bluetooth base.
uint16_t shortUuid(const std::string& uuid) {
    static const uint8_t base[16] = {0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00,
                                     0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB};
    if (uuid.size() != 16) return 0;
    for (int i = 0; i < 16; ++i) {
        if (i == 2 || i == 3) continue;
        if (static_cast<uint8_t>(uuid[i]) != base[i]) return 0;
    }
    return static_cast<uint16_t>((static_cast<uint8_t>(uuid[2]) << 8) | static_cast<uint8_t>(uuid[3]));
}

uint16_t le16(const Bytes& data, size_t at) {
    return static_cast<uint16_t>(data[at] | (data[at + 1] << 8));
}

// SMP, where this side plays a remote central and starts the pairing.
constexpr uint16_t kSmpCid = 0x0006;
constexpr uint8_t kSmpPairingRequest = 0x01;
constexpr uint8_t kSmpPairingResponse = 0x02;
constexpr uint8_t kSmpPairingConfirm = 0x03;
constexpr uint8_t kSmpPairingRandom = 0x04;
constexpr uint8_t kSmpPairingFailed = 0x05;
constexpr uint8_t kSmpEncryptionInformation = 0x06;
constexpr uint8_t kSmpCentralIdentification = 0x07;
constexpr uint8_t kSmpSecurityRequest = 0x0B;
constexpr uint8_t kSmpPublicKey = 0x0C;
constexpr uint8_t kSmpDhKeyCheck = 0x0D;
// Why a pairing fails.
constexpr uint8_t kSmpAuthenticationRequirements = 0x03;
constexpr uint8_t kSmpConfirmValueFailed = 0x04;
constexpr uint8_t kSmpUnspecifiedReason = 0x08;
constexpr uint8_t kSmpInvalidParameters = 0x0A;
constexpr uint8_t kSmpDhKeyCheckFailed = 0x0B;
// IO capabilities and authentication requirements.
constexpr uint8_t kIoDisplayYesNo = 0x01;
constexpr uint8_t kIoKeyboardOnly = 0x02;
constexpr uint8_t kIoNoInputNoOutput = 0x03;
constexpr uint8_t kIoKeyboardDisplay = 0x04;
constexpr uint8_t kAuthBonding = 0x01;
constexpr uint8_t kAuthMitm = 0x04;
constexpr uint8_t kAuthSecureConnections = 0x08;
// The responder's key distribution: its encryption key (legacy pairing only).
constexpr uint8_t kKeyEncryption = 0x01;

// HCI events of encryption.
constexpr uint8_t kEncryptionChange = 0x08;
constexpr uint8_t kEncryptionKeyRefreshComplete = 0x30;
constexpr uint8_t kLeLongTermKeyRequest = 0x05;

uint8_t securityOf(v1::BluetoothLinkSecurity security) {
    switch (security) {
        case v1::BLUETOOTH_LINK_SECURITY_ENCRYPTED:
            return kSecurityEncrypted;
        case v1::BLUETOOTH_LINK_SECURITY_AUTHENTICATED:
            return kSecurityAuthenticated;
        default:
            return kSecurityNone;
    }
}

Block randomNonce() { return secureRandomArray<16>(); }

// `size` octets as SMP carries them (least significant first), most significant first.
template <typename Out>
Out mostFirst(const Bytes& pdu, size_t at) {
    Out out{};
    for (size_t i = 0; i < out.size(); ++i) out[i] = pdu[at + out.size() - 1 - i];
    return out;
}

// A value most significant first, put as SMP carries it.
template <typename In>
void putLeastFirst(Bytes& out, const In& value) {
    for (size_t i = value.size(); i > 0; --i) out.push_back(value[i - 1]);
}

SmpAddress smpAddress(uint8_t type, uint64_t address) {
    SmpAddress out{};
    out[0] = type;
    for (int i = 0; i < 6; ++i) out[1 + i] = static_cast<uint8_t>(address >> (40 - 8 * i));
    return out;
}

// The profiles over which a device the host has connected plays audio, from its Class of
// Device: A2DP for an audio and video device that renders audio, or is headphones, a
// loudspeaker, portable audio or hi-fi; the headset profile for a wearable headset, a hands-free
// device or car audio. 0 for anything else.
uint8_t audioProfiles(uint32_t classOfDevice) {
    constexpr uint32_t kAudioVideo = 0x04;
    constexpr uint32_t kRendering = 1u << 18;
    const uint32_t major = (classOfDevice >> 8) & 0x1F;
    const uint32_t minor = (classOfDevice >> 2) & 0x3F;
    if (major != kAudioVideo) return 0;
    uint8_t profiles = 0;
    if ((classOfDevice & kRendering) != 0 || minor == 0x05 || minor == 0x06 || minor == 0x07 ||
        minor == 0x0A) {
        profiles |= kHostAudioA2dp;
    }
    if (minor == 0x01 || minor == 0x02 || minor == 0x08) profiles |= kHostAudioHeadset;
    return profiles;
}

}  // namespace

// ---- Advertising ----

// The standard single set, which the stack uses when it has no multi-advertising: set 0.
void Controller::advertisingCommand(uint16_t opcode, Reader& in) {
    AdvertisingSet& set = mSets[0];
    const bool was = set.enabled;
    switch (opcode) {
        case op::LE_SET_ADVERTISING_PARAMETERS:
            in.skip(4);  // the interval's bounds
            set.type = in.u8();
            break;
        case op::LE_SET_ADVERTISING_DATA:
        case op::LE_SET_SCAN_RESPONSE_DATA: {
            const uint8_t length = std::min<uint8_t>(in.u8(), 31);
            Bytes data = in.bytes(31);
            data.resize(length);
            (opcode == op::LE_SET_ADVERTISING_DATA ? set.data : set.scanResponse) = data;
            break;
        }
        case op::LE_SET_ADVERTISING_ENABLE: {
            const bool enable = in.u8() != 0;
            if (enable && !mPeripheral) {
                // The host cannot advertise: the app hears its advertisement failed.
                complete(opcode, {kCommandDisallowed});
                return;
            }
            set.enabled = enable;
            break;
        }
        default:
            complete(opcode, {kUnknownCommand});
            return;
    }
    if (in.isShort()) {
        complete(opcode, {kInvalidParameters});
        return;
    }
    complete(opcode, {kSuccess});
    setChanged(0, was);
}

// Android's multi-advertising: each sub-command names its set.
void Controller::multiAdvertising(Reader& in) {
    const uint8_t sub = in.u8();
    auto done = [&](uint8_t code) { complete(op::LE_MULTI_ADVT, {code, sub}); };
    if (!mPeripheral) {
        done(kCommandDisallowed);
        return;
    }
    mMultiAdvertising = true;
    uint8_t number = 0;
    uint8_t type = 0;
    Bytes data;
    bool enable = false;
    switch (sub) {
        case kMultiParameters:
            in.skip(4);  // the interval's bounds
            type = in.u8();
            in.skip(1 + 6 + 1 + 6 + 1 + 1);  // own and peer addresses, channels, filter
            number = in.u8();
            in.u8();  // transmit power
            break;
        case kMultiData:
        case kMultiScanResponse: {
            const uint8_t length = std::min<uint8_t>(in.u8(), 31);
            data = in.bytes(31);
            data.resize(length);
            number = in.u8();
            break;
        }
        case kMultiRandomAddress:
            in.skip(6);
            number = in.u8();
            break;
        case kMultiEnable:
            enable = in.u8() != 0;
            number = in.u8();
            break;
        default:
            done(kUnknownCommand);
            return;
    }
    if (in.isShort() || number >= kAdvertisingSets) {
        done(kInvalidParameters);
        return;
    }
    AdvertisingSet& set = mSets[number];
    const bool was = set.enabled;
    if (sub == kMultiParameters) set.type = type;
    if (sub == kMultiData) set.data = data;
    if (sub == kMultiScanResponse) set.scanResponse = data;
    if (sub == kMultiEnable) set.enabled = enable;
    done(kSuccess);
    setChanged(number, was);
}

// A set changed: one that goes on the air, or one on the air whose data changed, goes to the
// host as it is. The database it offers is with the host already: the stack's Bluetooth app
// handed it over as the app added its services.
void Controller::setChanged(uint8_t number, bool was) {
    const AdvertisingSet& set = mSets[number];
    if (!set.enabled && !was) return;  // the settings of a set that is not on the air
    if (!mRadioOn) return;
    tellAdvertise(number);
}

// Tells the host what set `number` advertises now.
void Controller::tellAdvertise(uint8_t number) {
    const AdvertisingSet& set = mSets[number];
    v1::Envelope envelope;
    auto* advertise = envelope.mutable_bluetooth_advertise();
    advertise->set_on(set.enabled);
    advertise->set_connectable(set.connectable());
    advertise->set_scannable(set.scannable());
    advertise->set_data(std::string(set.data.begin(), set.data.end()));
    advertise->set_scan_response(std::string(set.scanResponse.begin(), set.scanResponse.end()));
    advertise->set_set(number);
    toHost(envelope);
    if (!set.enabled) mSets.erase(number);
}

// ---- The stack's GATT server database ----

// A connection from a remote central to the stack, as the stack sees one through the host.
Link& Controller::peripheralLink(uint64_t address, uint8_t type) {
    Link& made = addLink(address, true);
    made.peripheral = true;
    made.peerType = type;
    made.ownType = 0;
    made.ownAddress = mAddress;
    leConnectionComplete(kSuccess, &made, address, type, 0x01);
    return made;
}

// DSA_GATT_SERVICE: a part of a service the stack added, its last part, or a service it
// deleted. Elements of one service come in order and together (the stack's Bluetooth app sends
// a service's parts one after another), and a service is kept once its last part is here.
void Controller::gattService(const Bytes& params) {
    auto done = [&](uint8_t code) { complete(op::DSA_GATT_SERVICE, {code}); };
    if (params.empty()) {
        done(kInvalidParameters);
        return;
    }
    const uint8_t what = params[0];
    if (what == kServiceDeleted) {
        if (params.size() < 3) {
            done(kInvalidParameters);
            return;
        }
        done(kSuccess);
        if (mServed.erase(le16(params, 1)) != 0) tellServe();
        return;
    }
    if ((what != kServicePart && what != kServiceLastPart) ||
        (params.size() - 1) % kServiceElementSize != 0) {
        mServing.clear();
        done(kInvalidParameters);
        return;
    }
    for (size_t at = 1; at + kServiceElementSize <= params.size(); at += kServiceElementSize) {
        ServedElement element;
        element.type = params[at];
        element.handle = le16(params, at + 1);
        element.properties = params[at + 3];
        // The stack checks every request against the permissions itself; the host asks a
        // central for the same protection before it passes one on.
        element.permissions = le16(params, at + 4);
        element.uuid.assign(params.begin() + static_cast<ptrdiff_t>(at + 6),
                            params.begin() + static_cast<ptrdiff_t>(at + kServiceElementSize));
        mServing.push_back(std::move(element));
    }
    if (what == kServicePart) {
        done(kSuccess);
        return;
    }
    std::vector<ServedElement> elements = std::move(mServing);
    mServing.clear();
    if (elements.empty() || (elements[0].type != kElementPrimaryService &&
                             elements[0].type != kElementSecondaryService)) {
        done(kInvalidParameters);
        return;
    }
    // The service as the protocol carries it: the service, then each characteristic (its
    // declaration just before its value) and descriptor. An included service's declaration is
    // left out: the host's GATT servers cannot declare one.
    std::vector<v1::BluetoothGattAttribute> service;
    uint16_t last = elements[0].handle;
    for (const auto& element : elements) last = std::max(last, element.handle);
    for (const auto& element : elements) {
        v1::BluetoothGattAttribute attribute;
        attribute.set_uuid(element.uuid);
        switch (element.type) {
            case kElementPrimaryService:
            case kElementSecondaryService:
                if (&element != &elements[0]) continue;  // one service at a time
                attribute.set_handle(element.handle);
                attribute.set_kind(element.type == kElementPrimaryService
                                       ? v1::BLUETOOTH_GATT_KIND_PRIMARY_SERVICE
                                       : v1::BLUETOOTH_GATT_KIND_SECONDARY_SERVICE);
                attribute.set_end_handle(last);
                break;
            case kElementCharacteristic:
                if (element.handle < 2) continue;
                attribute.set_handle(element.handle - 1u);
                attribute.set_value_handle(element.handle);
                attribute.set_kind(v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC);
                attribute.set_properties(element.properties);
                attribute.set_permissions(element.permissions);
                break;
            case kElementDescriptor:
                attribute.set_handle(element.handle);
                attribute.set_kind(v1::BLUETOOTH_GATT_KIND_DESCRIPTOR);
                attribute.set_permissions(element.permissions);
                break;
            default:
                continue;
        }
        service.push_back(std::move(attribute));
    }
    done(kSuccess);
    mServed[elements[0].handle] = std::move(service);
    tellServe();
}

// Gives the host the whole database the stack serves now, in handle order. An empty one takes
// it down.
void Controller::tellServe() {
    if (!mRadioOn) return;  // given again when the host's radio comes on
    v1::Envelope envelope;
    auto* serve = envelope.mutable_bluetooth_serve();
    for (const auto& [start, service] : mServed) {
        for (const auto& attribute : service) *serve->add_attributes() = attribute;
    }
    toHost(envelope);
}

// The stack reset its controller or closed the HAL: its GATT server is gone.
void Controller::clearServed() {
    mServing.clear();
    if (mServed.empty()) return;
    mServed.clear();
    tellServe();
}

// DSA_HOST_AUDIO: the audio devices the host has connected over BR/EDR, and their profiles,
// so the stack's Bluetooth app shows them to apps as connected. The host keeps playing to them
// itself; the controller never carries their audio.
void Controller::tellHostAudio(bool always) {
    std::vector<std::pair<uint64_t, uint8_t>> now;
    if (mRadioOn) {
        for (const auto& device : mPaired) {
            const uint8_t profiles = audioProfiles(device.classOfDevice);
            if (device.connected && device.classic && profiles != 0 && now.size() < kMaxHostAudio) {
                now.emplace_back(device.address, profiles);
            }
        }
    }
    if (!always && now == mHostAudio) return;
    mHostAudio = now;
    Bytes out{op::DSA_HOST_AUDIO, static_cast<uint8_t>(now.size())};
    for (const auto& [address, profiles] : now) {
        // The address in the order it is printed, as Android's getRemoteDevice takes it.
        for (int shift = 40; shift >= 0; shift -= 8) out.push_back(static_cast<uint8_t>(address >> shift));
        out.push_back(profiles);
    }
    event(kVendorSpecificEvent, out);
}

// ---- This side as a client of the stack's GATT server ----

void Controller::clientAsk(Link& link, ClientOp op) {
    link.clientOps.push_back(std::move(op));
    clientNext(link);
}

// Sends the next request of this side's, once the last is answered. ATT allows one at a time.
// Nothing goes while the link is being given the protection the host said it has.
void Controller::clientNext(Link& link) {
    while (!link.securing && !link.clientBusy && !link.clientOps.empty()) {
        const ClientOp& next = link.clientOps.front();
        Bytes pdu;
        switch (next.kind) {
            case ClientOp::Kind::Mtu:
                pdu = {kAttMtuRequest};
                put16(pdu, next.offset);
                break;
            case ClientOp::Kind::Read:
                if (next.offset == 0) {
                    pdu = {kAttRead};
                    put16(pdu, next.handle);
                } else {
                    pdu = {kAttReadBlob};
                    put16(pdu, next.handle);
                    put16(pdu, next.offset);
                }
                break;
            case ClientOp::Kind::Write:
                pdu = {kAttWrite};
                put16(pdu, next.handle);
                putBytes(pdu, next.value);
                break;
            case ClientOp::Kind::Prepare:
                pdu = {kAttPrepareWrite};
                put16(pdu, next.handle);
                put16(pdu, next.offset);
                putBytes(pdu, next.value);
                break;
            case ClientOp::Kind::Execute:
                // `offset` 1 marks the execute that cancels a write that failed half way.
                pdu = {kAttExecuteWrite, static_cast<uint8_t>(next.offset == 1 ? 0x00 : 0x01)};
                break;
            case ClientOp::Kind::Command:
                pdu = {kAttWriteCommand};
                put16(pdu, next.handle);
                putBytes(pdu, next.value);
                // Nobody answers a command.
                sendL2cap(link, kAttCid, pdu);
                link.clientOps.pop_front();
                continue;
        }
        link.clientBusy = true;
        sendL2cap(link, kAttCid, pdu);
    }
}

// The stack's GATT server answered this side's request.
void Controller::clientAnswer(Link& link, const Bytes& pdu) {
    if (!link.clientBusy || link.clientOps.empty() || pdu.empty()) return;
    ClientOp asked = std::move(link.clientOps.front());
    link.clientOps.pop_front();
    link.clientBusy = false;
    const uint8_t opcode = pdu[0];
    const bool failed = opcode == kAttError;
    const uint8_t error = failed && pdu.size() >= 5 ? pdu[4] : kUnlikelyError;
    const uint16_t handle = link.handle;

    switch (asked.kind) {
        case ClientOp::Kind::Mtu:
            if (opcode == kAttMtuResponse && pdu.size() >= 3) {
                link.attMtu = std::clamp<uint16_t>(std::min(asked.offset, le16(pdu, 1)), 23, kCentralMtu);
            }
            break;
        case ClientOp::Kind::Read:
            if (opcode == kAttReadResponse || opcode == kAttReadBlobResponse) {
                answerCentral(asked.requestId, 0, Bytes(pdu.begin() + 1, pdu.end()));
            } else {
                answerCentral(asked.requestId, error, {});
            }
            break;
        case ClientOp::Kind::Write:
        case ClientOp::Kind::Execute:
            if (opcode == kAttWriteResponse || opcode == kAttExecuteWriteResponse) {
                answerCentral(asked.requestId, 0, {});
            } else {
                answerCentral(asked.requestId, error, {});
            }
            break;
        case ClientOp::Kind::Prepare:
            if (opcode != kAttPrepareWriteResponse) {
                // The write ends here: the pieces after it and its execute are dropped, and
                // what was prepared is cancelled.
                while (!link.clientOps.empty() && link.clientOps.front().requestId == asked.requestId) {
                    link.clientOps.pop_front();
                }
                ClientOp cancel;
                cancel.kind = ClientOp::Kind::Execute;
                cancel.offset = 1;  // cancels what was prepared
                link.clientOps.push_front(cancel);
                answerCentral(asked.requestId, error, {});
            }
            break;
        case ClientOp::Kind::Command:
            break;
    }
    Link* still = this->link(handle);
    if (still != nullptr) clientNext(*still);
}

// ---- Remote centrals ----

void Controller::answerCentral(uint32_t requestId, uint8_t attError, const Bytes& value) {
    if (requestId == 0) return;
    v1::Envelope envelope;
    auto* answer = envelope.mutable_bluetooth_central_answer();
    answer->set_request_id(requestId);
    answer->set_att_error(attError);
    answer->set_value(std::string(value.begin(), value.end()));
    toHost(envelope);
}

// A remote central asked something of the database the host publishes: the stack is asked
// the same over that central's connection, which opens first if there is none.
void Controller::centralRequest(const v1::BluetoothCentralRequest& request, int64_t nowMs) {
    const uint32_t id = request.request_id();
    if (!mOpen || !mRadioOn) {
        answerCentral(id, kUnlikelyError, {});
        return;
    }
    const uint64_t central = request.central() & 0xFFFF'FFFF'FFFFull;
    Link* found = nullptr;
    for (auto& [handle, link] : mLinks) {
        if (link.peripheral && link.address == central) found = &link;
    }
    if (found == nullptr) {
        const uint8_t type = request.central_type() == v1::BLUETOOTH_ADDRESS_TYPE_RANDOM ? 1 : 0;
        found = &peripheralLink(central, type);
        // The central's MTU, as the host agreed it: the app's onMtuChanged hears it.
        ClientOp mtu;
        mtu.kind = ClientOp::Kind::Mtu;
        mtu.offset = static_cast<uint16_t>(std::clamp<uint32_t>(request.mtu(), 23, kCentralMtu));
        found->clientOps.push_back(mtu);
    }
    Link& link = *found;
    // The stack hears the link is as protected as the central's own connection to the host
    // before it is asked anything, so it grants or refuses as it would on a phone.
    raiseSecurity(link, securityOf(request.security()), nowMs);
    const uint16_t handle = static_cast<uint16_t>(request.handle());
    const Bytes value(request.value().begin(), request.value().end());
    ClientOp op;
    op.requestId = id;
    op.handle = handle;
    switch (request.kind()) {
        case v1::BLUETOOTH_CENTRAL_REQUEST_KIND_READ:
            op.kind = ClientOp::Kind::Read;
            op.offset = static_cast<uint16_t>(request.offset());
            clientAsk(link, op);
            return;
        case v1::BLUETOOTH_CENTRAL_REQUEST_KIND_WRITE: {
            const size_t room = static_cast<size_t>(std::max<int>(link.attMtu - 3, 20));
            if (request.offset() == 0 && value.size() <= room) {
                op.kind = ClientOp::Kind::Write;
                op.value = value;
                clientAsk(link, op);
                return;
            }
            // A long write: prepared in pieces at their offsets, then executed, as a central
            // writes one; the app sees it as a prepared write.
            const size_t piece = static_cast<size_t>(std::max<int>(link.attMtu - 5, 18));
            size_t at = 0;
            do {
                ClientOp prepare = op;
                prepare.kind = ClientOp::Kind::Prepare;
                prepare.offset = static_cast<uint16_t>(request.offset() + at);
                const size_t size = std::min(piece, value.size() - at);
                prepare.value.assign(value.begin() + static_cast<ptrdiff_t>(at),
                                     value.begin() + static_cast<ptrdiff_t>(at + size));
                link.clientOps.push_back(prepare);
                at += size;
            } while (at < value.size());
            ClientOp execute = op;
            execute.kind = ClientOp::Kind::Execute;
            clientAsk(link, execute);
            return;
        }
        case v1::BLUETOOTH_CENTRAL_REQUEST_KIND_WRITE_WITHOUT_RESPONSE:
            op.kind = ClientOp::Kind::Command;
            op.requestId = 0;  // the host waits for nothing
            op.value = value;
            clientAsk(link, op);
            return;
        case v1::BLUETOOTH_CENTRAL_REQUEST_KIND_SUBSCRIBE: {
            // The characteristic's client configuration, as the stack declared it.
            uint16_t configuration = 0;
            for (const auto& [start, service] : mServed) {
                bool after = false;
                for (const auto& attribute : service) {
                    if (attribute.kind() == v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC) {
                        after = attribute.value_handle() == handle;
                    } else if (after && attribute.kind() == v1::BLUETOOTH_GATT_KIND_DESCRIPTOR &&
                               shortUuid(attribute.uuid()) == kClientConfiguration) {
                        configuration = static_cast<uint16_t>(attribute.handle());
                        break;
                    }
                }
                if (configuration != 0) break;
            }
            if (configuration == 0) {
                answerCentral(id, kAttributeNotFound, {});
                return;
            }
            op.kind = ClientOp::Kind::Write;
            op.handle = configuration;
            put16(op.value, static_cast<uint16_t>(request.subscription() & 0x03));
            clientAsk(link, op);
            return;
        }
        default:
            answerCentral(id, kUnlikelyError, {});
            return;
    }
}

void Controller::centralGone(uint64_t central) {
    const uint64_t address = central & 0xFFFF'FFFF'FFFFull;
    for (auto& [handle, link] : mLinks) {
        if (link.peripheral && link.address == address) {
            dropLink(handle, kRemoteUserTerminated, true);
            return;
        }
    }
}

// The stack notified or indicated a value to a central: the host sends it on.
void Controller::serverValue(Link& link, const Bytes& pdu) {
    if (pdu.size() < 3) return;
    const bool indication = pdu[0] == kAttIndication;
    const uint32_t id = mNextNotify++;
    if (mNextNotify == 0) mNextNotify = 1;
    v1::Envelope envelope;
    auto* notify = envelope.mutable_bluetooth_server_notify();
    notify->set_request_id(id);
    notify->set_central(link.address);
    notify->set_handle(le16(pdu, 1));
    notify->set_value(std::string(pdu.begin() + 3, pdu.end()));
    notify->set_indication(indication);
    if (indication) link.indicationRequest = id;
    toHost(envelope);
}

// The host sent a value on. An indication is confirmed to the stack once the central has it;
// one the central never got ends that central's connection, as a central that does not
// confirm would.
void Controller::serverNotified(const v1::BluetoothServerNotified& notified) {
    for (auto& [handle, link] : mLinks) {
        if (link.indicationRequest == 0 || link.indicationRequest != notified.request_id()) continue;
        link.indicationRequest = 0;
        if (notified.outcome() == v1::BLUETOOTH_OUTCOME_OK) {
            sendL2cap(link, kAttCid, {kAttConfirmation});
        } else {
            dropLink(handle, kRemoteUserTerminated, true);
        }
        return;
    }
}

// ---- A remote central's protection ----
//
// The host's link to a central is encrypted when the central paired with the host; the host
// says so with each of that central's requests. A phone's controller reports its link's
// encryption to the stack with an Encryption Change event (an Encryption Key Refresh Complete
// when an encrypted link takes a new key), and the stack grants an attribute that asks for
// encryption only over a link encrypted with a key it keeps for that device. So this side,
// playing that central, gives the stack the same: it encrypts with the key the stack keeps
// for the central, or pairs first as a central would (Secure Connections numeric comparison
// for an authenticated link, which the agent confirms for a device the host paired; Just
// Works for one encrypted without that protection) and then encrypts.

void Controller::raiseSecurity(Link& link, uint8_t wanted, int64_t nowMs) {
    if (wanted <= link.security || wanted <= link.wantedSecurity) return;
    link.wantedSecurity = wanted;
    if (link.securing) return;  // the pairing under way looks again when it ends
    link.securing = true;
    link.securingSinceMs = nowMs;
    link.securingFor = wanted;
    const auto bond = mCentralBonds.find(link.address);
    if (bond != mCentralBonds.end() && bond->second.level >= wanted) {
        askKey(link, bond->second.ediv, bond->second.rand, bond->second.level);
        return;
    }
    startPairing(link, false);
}

// The central starts encryption: the stack is asked for the key named by `ediv` and `rand`.
void Controller::askKey(Link& link, uint16_t ediv, const std::array<uint8_t, 8>& rand, uint8_t level) {
    link.keyAsked = true;
    link.keyLevel = level;
    Bytes out;
    put16(out, link.handle);
    putBytes(out, rand.data(), rand.size());
    put16(out, ediv);
    leMeta(kLeLongTermKeyRequest, out);
}

// The stack answered the key request: with a key the link is encrypted, as the stack hears in
// the event a controller sends; without one, a key it no longer keeps is paired for anew.
void Controller::keyAnswered(Link& link, bool given, int64_t nowMs) {
    link.keyAsked = false;
    const bool pairing = link.central.state == CentralPairing::State::WaitingForEncryption;
    if (!given) {
        if (pairing) {
            failPairing(link, kSmpUnspecifiedReason, nowMs);
        } else {
            if (mCentralBonds.erase(link.address) > 0) saveCentralBonds();
            startPairing(link, false);
        }
        return;
    }
    Bytes out{0x00};  // success
    put16(out, link.handle);
    if (link.security != kSecurityNone) {
        event(kEncryptionKeyRefreshComplete, out);
    } else {
        put8(out, 0x01);  // encryption on
        event(kEncryptionChange, out);
    }
    link.security = link.keyLevel;
    if (!pairing) {
        securityDone(link, nowMs);
        return;
    }
    // Legacy pairing: the stack hands over the key it keeps, once the link is encrypted.
    if (!link.central.secure && (link.central.pres[6] & kKeyEncryption) != 0) {
        link.central.state = CentralPairing::State::WaitingForKeys;
        return;
    }
    link.central.keyed = link.central.secure;
    pairingDone(link, true, nowMs);
}

// A pairing request as a central sends one: bonding, Secure Connections, and protection from
// a man in the middle when the host's link has it (with the IO capabilities that ask for
// numeric comparison). `justWorks` asks without that protection, for a stack that would
// otherwise want a passkey typed in.
void Controller::startPairing(Link& link, bool justWorks) {
    CentralPairing& pairing = link.central;
    pairing = CentralPairing{};
    pairing.justWorks = justWorks;
    pairing.wanted = justWorks ? kSecurityEncrypted : link.securingFor;
    const bool mitm = pairing.wanted >= kSecurityAuthenticated;
    pairing.preq = {kSmpPairingRequest,
                    mitm ? kIoDisplayYesNo : kIoNoInputNoOutput,
                    0x00,  // no out-of-band data
                    static_cast<uint8_t>(kAuthBonding | kAuthSecureConnections | (mitm ? kAuthMitm : 0)),
                    16,
                    0x00,             // this side hands over no keys
                    kKeyEncryption};  // legacy pairing: the stack's encryption key
    pairing.state = CentralPairing::State::WaitingForResponse;
    sendL2cap(link, kSmpCid, Bytes(pairing.preq.begin(), pairing.preq.end()));
}

void Controller::failPairing(Link& link, uint8_t reason, int64_t nowMs) {
    sendL2cap(link, kSmpCid, {kSmpPairingFailed, reason});
    pairingDone(link, false, nowMs);
}

void Controller::pairingDone(Link& link, bool paired, int64_t nowMs) {
    const CentralPairing pairing = link.central;
    link.central = CentralPairing{};
    if (paired && pairing.keyed) {
        CentralBond bond;
        bond.level = pairing.level;
        if (!pairing.secure) {
            bond.ediv = pairing.ediv;
            bond.rand = pairing.rand;
        }
        mCentralBonds[link.address] = bond;
        saveCentralBonds();
    }
    securityDone(link, nowMs);
}

// The link is as protected as it gets now: the central's requests go on. A central whose
// connection the host said grew stronger meanwhile is given that too.
void Controller::securityDone(Link& link, int64_t nowMs) {
    link.securing = false;
    if (link.wantedSecurity > link.securingFor && link.wantedSecurity > link.security) {
        const uint8_t wanted = link.wantedSecurity;
        link.wantedSecurity = link.securingFor;
        raiseSecurity(link, wanted, nowMs);
        if (link.securing) return;
    }
    clientNext(link);
}

// The stack's side of a pairing this side started.
void Controller::centralSmp(Link& link, const Bytes& pdu, int64_t nowMs) {
    if (pdu.empty()) return;
    CentralPairing& pairing = link.central;
    const uint8_t code = pdu[0];
    using State = CentralPairing::State;
    if (code == kSmpPairingFailed) {
        if (pairing.state != State::Idle) pairingDone(link, false, nowMs);
        return;
    }
    if (code == kSmpSecurityRequest) {
        // The stack asks for protection: a central gives what its own connection has, and
        // nothing more.
        if (!link.securing && pairing.state == State::Idle && link.wantedSecurity > link.security) {
            link.securing = true;
            link.securingSinceMs = nowMs;
            link.securingFor = link.wantedSecurity;
            startPairing(link, false);
        }
        return;
    }
    const SmpAddress initiator = smpAddress(link.peerType, link.address);
    const SmpAddress responder = smpAddress(link.ownType, link.ownAddress);
    switch (pairing.state) {
        case State::WaitingForResponse: {
            if (code != kSmpPairingResponse || pdu.size() != 7) {
                failPairing(link, kSmpUnspecifiedReason, nowMs);
                return;
            }
            std::copy(pdu.begin(), pdu.end(), pairing.pres.begin());
            pairing.secure = (pairing.preq[3] & pairing.pres[3] & kAuthSecureConnections) != 0;
            // The association model (Core specification Vol 3, Part H, 2.3.5.1).
            const bool mitm = ((pairing.preq[3] | pairing.pres[3]) & kAuthMitm) != 0;
            const uint8_t ours = pairing.preq[1];
            const uint8_t theirs = pairing.pres[1];
            const bool both = mitm && ours != kIoNoInputNoOutput && theirs != kIoNoInputNoOutput;
            const bool numeric = both && pairing.secure && (theirs == kIoDisplayYesNo || theirs == kIoKeyboardDisplay);
            const bool passkey = both && (theirs == kIoKeyboardOnly || (!pairing.secure && theirs == kIoKeyboardDisplay));
            if (passkey) {
                // The stack would ask for a passkey nobody types: asked again without
                // protection from a man in the middle, which gives an encrypted link.
                if (pairing.justWorks) {
                    failPairing(link, kSmpAuthenticationRequirements, nowMs);
                } else {
                    sendL2cap(link, kSmpCid, {kSmpPairingFailed, kSmpAuthenticationRequirements});
                    startPairing(link, true);
                }
                return;
            }
            pairing.level = numeric ? kSecurityAuthenticated : kSecurityEncrypted;
            if (pairing.secure) {
                if (!p256GenerateKey(pairing.privateKey, pairing.ownX, pairing.ownY)) {
                    failPairing(link, kSmpUnspecifiedReason, nowMs);
                    return;
                }
                Bytes out{kSmpPublicKey};
                putLeastFirst(out, pairing.ownX);
                putLeastFirst(out, pairing.ownY);
                sendL2cap(link, kSmpCid, out);
                pairing.state = State::WaitingForPublicKey;
            } else {
                // Legacy Just Works: the temporary key is zero.
                pairing.nonce = randomNonce();
                const Block confirm = smpC1(Block{}, pairing.nonce, pairing.preq, pairing.pres,
                                            link.peerType, link.address, link.ownType, link.ownAddress);
                Bytes out{kSmpPairingConfirm};
                putBytes(out, confirm.data(), confirm.size());
                sendL2cap(link, kSmpCid, out);
                pairing.state = State::WaitingForConfirm;
            }
            return;
        }
        case State::WaitingForPublicKey: {
            if (code != kSmpPublicKey || pdu.size() != 65) {
                failPairing(link, kSmpInvalidParameters, nowMs);
                return;
            }
            const Key256 x = mostFirst<Key256>(pdu, 1);
            const Key256 y = mostFirst<Key256>(pdu, 33);
            if (!p256SharedKey(pairing.privateKey, x, y, pairing.shared)) {
                failPairing(link, kSmpDhKeyCheckFailed, nowMs);
                return;
            }
            pairing.peerX = x;
            pairing.state = State::WaitingForConfirm;
            return;
        }
        case State::WaitingForConfirm: {
            if (code != kSmpPairingConfirm || pdu.size() != 17) {
                failPairing(link, kSmpUnspecifiedReason, nowMs);
                return;
            }
            Bytes out{kSmpPairingRandom};
            if (pairing.secure) {
                pairing.peerConfirm = mostFirst<Block>(pdu, 1);
                pairing.nonce = randomNonce();
                putLeastFirst(out, pairing.nonce);
            } else {
                std::copy(pdu.begin() + 1, pdu.end(), pairing.peerConfirm.begin());
                putBytes(out, pairing.nonce.data(), pairing.nonce.size());
            }
            sendL2cap(link, kSmpCid, out);
            pairing.state = State::WaitingForRandom;
            return;
        }
        case State::WaitingForRandom: {
            if (code != kSmpPairingRandom || pdu.size() != 17) {
                failPairing(link, kSmpUnspecifiedReason, nowMs);
                return;
            }
            if (!pairing.secure) {
                Block random{};
                std::copy(pdu.begin() + 1, pdu.end(), random.begin());
                if (smpC1(Block{}, random, pairing.preq, pairing.pres, link.peerType, link.address,
                          link.ownType, link.ownAddress) != pairing.peerConfirm) {
                    failPairing(link, kSmpConfirmValueFailed, nowMs);
                    return;
                }
                // The short-term key encrypts the link; the stack names it by EDIV and Rand 0.
                pairing.state = State::WaitingForEncryption;
                askKey(link, 0, {}, pairing.level);
                return;
            }
            pairing.peerNonce = mostFirst<Block>(pdu, 1);
            if (smpF4(pairing.peerX, pairing.ownX, pairing.peerNonce, 0) != pairing.peerConfirm) {
                failPairing(link, kSmpConfirmValueFailed, nowMs);
                return;
            }
            Block ltk;
            smpF5(pairing.shared, pairing.nonce, pairing.peerNonce, initiator, responder, pairing.macKey, ltk);
            const std::array<uint8_t, 3> ioCap = {pairing.preq[3], pairing.preq[2], pairing.preq[1]};
            const Block check = smpF6(pairing.macKey, pairing.nonce, pairing.peerNonce, Block{}, ioCap,
                                      initiator, responder);
            Bytes out{kSmpDhKeyCheck};
            putLeastFirst(out, check);
            sendL2cap(link, kSmpCid, out);
            pairing.state = State::WaitingForCheck;
            return;
        }
        case State::WaitingForCheck: {
            if (code != kSmpDhKeyCheck || pdu.size() != 17) {
                failPairing(link, kSmpUnspecifiedReason, nowMs);
                return;
            }
            const std::array<uint8_t, 3> ioCap = {pairing.pres[3], pairing.pres[2], pairing.pres[1]};
            const Block expected = smpF6(pairing.macKey, pairing.peerNonce, pairing.nonce, Block{}, ioCap,
                                         responder, initiator);
            if (mostFirst<Block>(pdu, 1) != expected) {
                failPairing(link, kSmpDhKeyCheckFailed, nowMs);
                return;
            }
            // The stack confirmed (with the user's numeric comparison where it asked): the
            // link is encrypted with the key both worked out, which the stack names by 0.
            pairing.state = State::WaitingForEncryption;
            askKey(link, 0, {}, pairing.level);
            return;
        }
        case State::WaitingForKeys: {
            // The key itself stays with the stack: this side never checks one.
            if (code == kSmpEncryptionInformation) return;
            if (code == kSmpCentralIdentification && pdu.size() == 11) {
                pairing.ediv = le16(pdu, 1);
                std::copy(pdu.begin() + 3, pdu.end(), pairing.rand.begin());
                pairing.keyed = true;
                pairingDone(link, true, nowMs);
            }
            return;
        }
        default:
            // Keys handed over after a Secure Connections pairing, or anything else: taken.
            return;
    }
}

// ---- The central bonds' file ----
//
// One line per central: its address, the protection of the key the stack keeps for it, and
// the EDIV and Rand that name that key in an LE Long Term Key Request (both 0 for Secure
// Connections), in hexadecimal. The keys themselves stay with the stack. A line that does not
// read is skipped: that central is paired anew, as a controller that never saw it would.
//
// The file is written whole, to a new file that replaces the old one only once it is on disk,
// and only when a bond is added or forgotten; nothing reads or writes it otherwise. Should a
// write fail, the bonds stay in memory, and after a restart the stack is asked to pair again,
// which it answers without asking the user.

namespace {

constexpr char kBondFileHeader[] = "dsa-bluetooth central bonds 1";

}  // namespace

void Controller::loadCentralBonds() {
    if (mBondFile.empty()) return;
    std::ifstream in(mBondFile);
    std::string line;
    if (!in || !std::getline(in, line) || line != kBondFileHeader) return;
    while (std::getline(in, line)) {
        unsigned long long address = 0, rand = 0;
        unsigned level = 0, ediv = 0;
        char rest = 0;
        if (std::sscanf(line.c_str(), "%12llx %2x %4x %16llx %c", &address, &level, &ediv, &rand, &rest) != 4 ||
            address == 0 || address > 0xFFFFFFFFFFFFull || level == kSecurityNone || level > kSecurityAuthenticated ||
            ediv > 0xFFFF) {
            continue;
        }
        CentralBond bond;
        bond.level = static_cast<uint8_t>(level);
        bond.ediv = static_cast<uint16_t>(ediv);
        for (size_t i = 0; i < bond.rand.size(); ++i) bond.rand[i] = static_cast<uint8_t>(rand >> (8 * i));
        mCentralBonds[address] = bond;
    }
}

void Controller::saveCentralBonds() const {
    if (mBondFile.empty()) return;
    std::ostringstream text;
    text << kBondFileHeader << '\n';
    for (const auto& [address, bond] : mCentralBonds) {
        unsigned long long rand = 0;
        for (size_t i = 0; i < bond.rand.size(); ++i) rand |= static_cast<unsigned long long>(bond.rand[i]) << (8 * i);
        char line[64];
        std::snprintf(line, sizeof(line), "%012llx %02x %04x %016llx\n", static_cast<unsigned long long>(address),
                      static_cast<unsigned>(bond.level), static_cast<unsigned>(bond.ediv), rand);
        text << line;
    }
    const std::string data = text.str();
    const std::string next = mBondFile + ".new";
    const int fd = ::open(next.c_str(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    if (fd < 0) return;
    size_t written = 0;
    while (written < data.size()) {
        const ssize_t n = ::write(fd, data.data() + written, data.size() - written);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) break;
        written += static_cast<size_t>(n);
    }
    const bool whole = written == data.size() && ::fsync(fd) == 0;
    ::close(fd);
    if (!whole || std::rename(next.c_str(), mBondFile.c_str()) != 0) ::unlink(next.c_str());
}

}  // namespace dsa::bluetooth
