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

#include <algorithm>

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
        // The permissions (at + 4) stay with the stack, which checks every request itself.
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
                break;
            case kElementDescriptor:
                attribute.set_handle(element.handle);
                attribute.set_kind(v1::BLUETOOTH_GATT_KIND_DESCRIPTOR);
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
void Controller::clientNext(Link& link) {
    while (!link.clientBusy && !link.clientOps.empty()) {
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
void Controller::centralRequest(const v1::BluetoothCentralRequest& request) {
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

}  // namespace dsa::bluetooth
