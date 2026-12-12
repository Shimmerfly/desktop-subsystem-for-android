// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "controller.h"

#include <algorithm>
#include <utility>

#include "hci_opcodes.h"

namespace dsa::bluetooth {

namespace {

// HCI error codes.
constexpr uint8_t kSuccess = 0x00;
constexpr uint8_t kUnknownCommand = 0x01;
constexpr uint8_t kUnknownConnection = 0x02;
constexpr uint8_t kPageTimeout = 0x04;
constexpr uint8_t kAuthenticationFailure = 0x05;
constexpr uint8_t kCommandDisallowed = 0x0C;
constexpr uint8_t kRemoteUserTerminated = 0x13;
constexpr uint8_t kLocalHostTerminated = 0x16;
constexpr uint8_t kPairingNotAllowed = 0x18;
constexpr uint8_t kUnspecifiedError = 0x1F;

// HCI events.
constexpr uint8_t kInquiryComplete = 0x01;
constexpr uint8_t kInquiryResult = 0x02;
constexpr uint8_t kConnectionComplete = 0x03;
constexpr uint8_t kConnectionRequest = 0x04;
constexpr uint8_t kDisconnectionComplete = 0x05;
constexpr uint8_t kAuthenticationComplete = 0x06;
constexpr uint8_t kRemoteNameComplete = 0x07;
constexpr uint8_t kEncryptionChange = 0x08;
constexpr uint8_t kRemoteFeaturesComplete = 0x0B;
constexpr uint8_t kRemoteVersionComplete = 0x0C;
constexpr uint8_t kCommandComplete = 0x0E;
constexpr uint8_t kCommandStatus = 0x0F;
constexpr uint8_t kCompletedPackets = 0x13;
constexpr uint8_t kLinkKeyRequest = 0x17;
constexpr uint8_t kLinkKeyNotification = 0x18;
constexpr uint8_t kClockOffsetComplete = 0x1C;
constexpr uint8_t kPacketTypeChanged = 0x1D;
constexpr uint8_t kInquiryResultWithRssi = 0x22;
constexpr uint8_t kRemoteExtendedFeaturesComplete = 0x23;
constexpr uint8_t kExtendedInquiryResult = 0x2F;
constexpr uint8_t kIoCapabilityRequest = 0x31;
constexpr uint8_t kIoCapabilityResponse = 0x32;
constexpr uint8_t kUserConfirmationRequest = 0x33;
constexpr uint8_t kSimplePairingComplete = 0x36;
constexpr uint8_t kLeMeta = 0x3E;

// LE meta subevents.
constexpr uint8_t kLeConnectionComplete = 0x01;
constexpr uint8_t kLeAdvertisingReport = 0x02;
constexpr uint8_t kLeConnectionUpdateComplete = 0x03;
constexpr uint8_t kLeRemoteFeaturesComplete = 0x04;

// The controller's LMP features (page 0): 3- and 5-slot packets, encryption, slot offset,
// timing accuracy, EDR 2 and 3 Mb/s, interlaced inquiry scan, inquiry results with RSSI,
// LE, extended inquiry response, LE and BR/EDR at once, secure simple pairing, encapsulated
// PDUs, non-flushable packets, and extended features. No role switch, sniff, SCO or eSCO:
// the host's audio stays on the host.
constexpr uint64_t kFeatures = (1ull << 0) | (1ull << 1) | (1ull << 2) | (1ull << 3) | (1ull << 4) |
                               (1ull << 25) | (1ull << 26) | (1ull << 28) | (1ull << 30) |
                               (1ull << 38) | (1ull << 48) | (1ull << 49) | (1ull << 51) |
                               (1ull << 52) | (1ull << 54) | (1ull << 63);
// What a remote device is said to support: the same, less LE (it is a BR/EDR link).
constexpr uint64_t kRemoteFeatures = kFeatures & ~(1ull << 38);
// Page 1, the host's features: secure simple pairing and LE.
constexpr uint64_t kHostFeatures = 0x03;
// LE features: encryption.
constexpr uint64_t kLeFeatures = 0x01;
constexpr uint64_t kLeStates = 0x000003FFFFFFFFFFull;
constexpr uint16_t kManufacturer = 0x05F1;
constexpr uint8_t kVersion50 = 0x09;

// An LE link's parameters, as the controller reports them.
constexpr uint16_t kConnectionInterval = 0x0018;
constexpr uint16_t kSupervisionTimeout = 0x01F4;

Bytes randomBytes(size_t count) {
    Bytes out(count);
    secureRandom(out.data(), out.size());
    return out;
}

Bytes encode(const v1::Envelope& envelope) {
    const std::string bytes = envelope.SerializeAsString();
    return Bytes(bytes.begin(), bytes.end());
}

uint8_t typeOf(v1::BluetoothAddressType type) {
    return type == v1::BLUETOOTH_ADDRESS_TYPE_RANDOM ? 1 : 0;
}

v1::BluetoothAddressType typeTo(uint8_t type) {
    return (type & 1) ? v1::BLUETOOTH_ADDRESS_TYPE_RANDOM : v1::BLUETOOTH_ADDRESS_TYPE_PUBLIC;
}

// Extended inquiry response data with the device's complete name, 240 octets.
Bytes eirWithName(const std::string& name) {
    Bytes eir;
    if (!name.empty()) {
        const size_t length = std::min<size_t>(name.size(), 238);
        eir.push_back(static_cast<uint8_t>(length + 1));
        eir.push_back(0x09);
        eir.insert(eir.end(), name.begin(), name.begin() + static_cast<ptrdiff_t>(length));
    }
    eir.resize(240, 0);
    return eir;
}

Bytes name248(const std::string& name) {
    Bytes out(name.begin(), name.begin() + static_cast<ptrdiff_t>(std::min<size_t>(name.size(), 247)));
    out.resize(248, 0);
    return out;
}

}  // namespace

Controller::Controller(std::string bondFile) : mBondFile(std::move(bondFile)) {
    loadCentralBonds();
}

// ---- Out ----

void Controller::event(uint8_t code, const Bytes& params) {
    Bytes packet;
    packet.push_back(code);
    packet.push_back(static_cast<uint8_t>(std::min<size_t>(params.size(), 255)));
    packet.insert(packet.end(), params.begin(), params.begin() + std::min<ptrdiff_t>(params.size(), 255));
    mOut.push_back({Outgoing::Kind::Event, std::move(packet)});
}

void Controller::complete(uint16_t opcode, const Bytes& params) {
    Bytes out;
    put8(out, 1);
    put16(out, opcode);
    putBytes(out, params);
    event(kCommandComplete, out);
}

void Controller::status(uint8_t code, uint16_t opcode) {
    Bytes out;
    put8(out, code);
    put8(out, 1);
    put16(out, opcode);
    event(kCommandStatus, out);
}

void Controller::leMeta(uint8_t subevent, const Bytes& params) {
    Bytes out;
    put8(out, subevent);
    putBytes(out, params);
    event(kLeMeta, out);
}

void Controller::sendAcl(Link& link, const Bytes& pdu) {
    const size_t piece = link.le ? kLeBufferLength : kAclBufferLength;
    size_t at = 0;
    bool first = true;
    do {
        const size_t size = std::min(piece, pdu.size() - at);
        Bytes packet;
        // Packet boundary: the first piece of a flushable frame (0b10), then continuations
        // (0b01).
        put16(packet, static_cast<uint16_t>(link.handle | ((first ? 0x2 : 0x1) << 12)));
        put16(packet, static_cast<uint16_t>(size));
        packet.insert(packet.end(), pdu.begin() + static_cast<ptrdiff_t>(at),
                      pdu.begin() + static_cast<ptrdiff_t>(at + size));
        mOut.push_back({Outgoing::Kind::Acl, std::move(packet)});
        at += size;
        first = false;
    } while (at < pdu.size());
}

void Controller::sendL2cap(Link& link, uint16_t cid, const Bytes& payload) {
    Bytes pdu;
    put16(pdu, static_cast<uint16_t>(payload.size()));
    put16(pdu, cid);
    putBytes(pdu, payload);
    sendAcl(link, pdu);
}

void Controller::toHost(const v1::Envelope& envelope) {
    mOut.push_back({Outgoing::Kind::Host, encode(envelope)});
}

uint32_t Controller::request(Pending pending, int64_t nowMs) {
    const uint32_t id = mNextRequest++;
    if (mNextRequest == 0) mNextRequest = 1;
    pending.sentMs = nowMs;
    mPending[id] = pending;
    return id;
}

void Controller::sendUse() {
    v1::Envelope envelope;
    auto* use = envelope.mutable_bluetooth_use();
    use->set_hal(mOpen);
    mBusyTold = mOpen && busy();
    use->set_busy(mBusyTold);
    toHost(envelope);
}

// The host hears when the stack starts or stops holding something for an app, so the agent
// keeps the adapter on while it does.
void Controller::tellBusy() {
    if (mOpen && (mOpen && busy()) != mBusyTold) sendUse();
}

bool Controller::busy() const {
    if (mLeScan || mInquiry || mInitiating.active) return true;
    for (const auto& [number, set] : mSets) {
        if (set.enabled) return true;
    }
    for (const auto& [handle, link] : mLinks) {
        // Over LE every connection is an app's; over BR/EDR one is while an app's RFCOMM
        // socket is open on it (the stack's own profile connections are not).
        if (link.le) return true;
        for (const auto& [dlci, dlc] : link.dlcs) {
            if (dlc.stream != 0) return true;
        }
    }
    return false;
}

size_t Controller::advertisingSets() const {
    size_t count = 0;
    for (const auto& [number, set] : mSets) count += set.enabled ? 1 : 0;
    return count;
}

void Controller::sendScan() {
    v1::Envelope envelope;
    auto* scan = envelope.mutable_bluetooth_scan();
    scan->set_le(mLeScan && mRadioOn);
    scan->set_classic(mInquiry && mRadioOn);
    toHost(envelope);
}

std::vector<Outgoing> Controller::take() {
    tellBusy();
    std::vector<Outgoing> out(std::make_move_iterator(mOut.begin()), std::make_move_iterator(mOut.end()));
    mOut.clear();
    return out;
}

// ---- Lifecycle ----

void Controller::open(int64_t nowMs) {
    mOpen = true;
    mOpenedMs = nowMs;
    sendUse();
}

void Controller::close() {
    for (auto& [handle, link] : mLinks) {
        if (link.hostLink != 0) {
            v1::Envelope envelope;
            envelope.mutable_bluetooth_disconnect()->set_link(link.hostLink);
            toHost(envelope);
        }
    }
    mLinks.clear();
    mPending.clear();
    mIncoming.clear();
    mLeScan = false;
    mInquiry = false;
    mInitiating = Initiating{};
    mSets.clear();
    // The host takes the database down as it hears the stack stopped.
    mServed.clear();
    mServing.clear();
    mHostAudio.clear();
    mMultiAdvertising = false;
    if (mOpen) {
        sendScan();
    }
    mOpen = false;
    sendUse();
}

void Controller::channelConnected() { sendUse(); }

bool Controller::ready(int64_t nowMs) const {
    return mAdapterKnown || nowMs - mOpenedMs >= kAdapterWaitMs;
}

// ---- Connections ----

Link* Controller::link(uint16_t handle) {
    auto found = mLinks.find(handle);
    return found == mLinks.end() ? nullptr : &found->second;
}

Link* Controller::linkTo(uint64_t address, bool le) {
    for (auto& [handle, link] : mLinks) {
        if (link.address == address && link.le == le) return &link;
    }
    return nullptr;
}

Link& Controller::addLink(uint64_t address, bool le) {
    while (mLinks.count(mNextHandle) != 0 || mNextHandle == 0) {
        mNextHandle = static_cast<uint16_t>((mNextHandle + 1) & 0x0EFF);
    }
    const uint16_t handle = mNextHandle;
    mNextHandle = static_cast<uint16_t>((mNextHandle + 1) & 0x0EFF);
    Link& link = mLinks[handle];
    link.handle = handle;
    link.address = address;
    link.le = le;
    return link;
}

void Controller::dropLink(uint16_t handle, uint8_t reason, bool tell) {
    Link* found = link(handle);
    if (found == nullptr) return;
    for (auto& [dlci, dlc] : found->dlcs) {
        if (dlc.stream != 0) {
            v1::Envelope envelope;
            envelope.mutable_bluetooth_rfcomm_close()->set_stream(dlc.stream);
            toHost(envelope);
        }
    }
    if (found->hostLink != 0) {
        v1::Envelope envelope;
        envelope.mutable_bluetooth_disconnect()->set_link(found->hostLink);
        toHost(envelope);
    }
    for (auto it = mPending.begin(); it != mPending.end();) {
        it = it->second.handle == handle ? mPending.erase(it) : std::next(it);
    }
    // A central's requests the stack never answered are answered for it, so the host does
    // not keep them.
    for (const ClientOp& op : found->clientOps) {
        if (op.requestId != 0) answerCentral(op.requestId, 0x0E, {});
    }
    mLinks.erase(handle);
    if (tell) {
        Bytes out;
        put8(out, kSuccess);
        put16(out, handle);
        put8(out, reason);
        event(kDisconnectionComplete, out);
    }
}

void Controller::connectionComplete(uint8_t code, uint64_t address, uint16_t handle) {
    Bytes out;
    put8(out, code);
    put16(out, handle);
    putAddress(out, address);
    put8(out, 0x01);  // ACL
    put8(out, 0x00);  // not encrypted
    event(kConnectionComplete, out);
}

void Controller::leConnectionComplete(uint8_t code, Link* made, uint64_t address, uint8_t type,
                                      uint8_t role) {
    Bytes out;
    put8(out, code);
    put16(out, made ? made->handle : 0);
    put8(out, role);  // 0 central, 1 peripheral
    put8(out, type);
    putAddress(out, address);
    put16(out, kConnectionInterval);
    put16(out, 0);
    put16(out, kSupervisionTimeout);
    put8(out, 0x00);
    leMeta(kLeConnectionComplete, out);
}

std::string Controller::nameOf(uint64_t address) const {
    for (const HostDevice& device : mPaired) {
        if (device.address == address && !device.name.empty()) return device.name;
    }
    auto found = mNames.find(address);
    return found == mNames.end() ? std::string() : found->second;
}

uint32_t Controller::classOf(uint64_t address) const {
    for (const HostDevice& device : mPaired) {
        if (device.address == address) return device.classOfDevice;
    }
    auto found = mClasses.find(address);
    return found == mClasses.end() ? 0 : found->second;
}

// The host's own connection to a paired BR/EDR device (a pair of headphones, say) shows in
// Android as the device connecting: the stack is asked to accept it, as from a device that
// pages the phone. A connection the host lost goes in Android too, unless the guest holds an
// RFCOMM connection over it.
void Controller::mirrorHostConnections() {
    if (!mOpen || !mRadioOn || (mScanEnable & 0x02) == 0) return;
    for (const HostDevice& device : mPaired) {
        if (!device.classic) continue;
        Link* existing = linkTo(device.address, false);
        if (device.connected && existing == nullptr && mIncoming.count(device.address) == 0) {
            mIncoming.insert(device.address);
            Bytes out;
            putAddress(out, device.address);
            put24(out, device.classOfDevice);
            put8(out, 0x01);
            event(kConnectionRequest, out);
        } else if (!device.connected && existing != nullptr && existing->mirrored) {
            const bool streams = std::any_of(existing->dlcs.begin(), existing->dlcs.end(),
                                             [](const auto& entry) { return entry.second.stream != 0; });
            if (!streams) dropLink(existing->handle, kRemoteUserTerminated, true);
        }
    }
}

// ---- Discovery ----

void Controller::endInquiry(bool tell) {
    if (!mInquiry) return;
    mInquiry = false;
    sendScan();
    if (tell) {
        Bytes out;
        put8(out, kSuccess);
        event(kInquiryComplete, out);
    }
}

// Asks the host to wait for each device an LE connection may go to, as a controller listens
// for all of them at once. The host connects when one comes in reach, from its own
// reconnection event; nothing is tried again on a timer. A device the host could not wait
// for is asked for again when it is heard advertising.
void Controller::initiate(int64_t nowMs) {
    Initiating& init = mInitiating;
    if (!init.active || !mRadioOn) return;
    std::vector<std::pair<uint8_t, uint64_t>> targets;
    if (init.acceptList) {
        targets.assign(mAcceptList.begin(), mAcceptList.end());
    } else {
        targets.push_back({init.peerType, init.peer});
    }
    for (const auto& target : targets) {
        const uint8_t type = target.first;
        const uint64_t address = target.second;
        if (linkTo(address, true) != nullptr || init.failed.count(address) != 0) continue;
        const bool waiting = std::any_of(init.waiting.begin(), init.waiting.end(),
                                         [&](const auto& entry) { return entry.second.second == address; });
        if (waiting) continue;
        Pending pending{Pending::Kind::LeConnect, 0, address, type, 0, 0, 0};
        pending.wait = true;
        const uint32_t id = request(pending, nowMs);
        init.waiting[id] = {type, address};
        v1::Envelope envelope;
        auto* connect = envelope.mutable_bluetooth_connect();
        connect->set_request_id(id);
        connect->set_address(address);
        connect->set_address_type(typeTo(type));
        connect->set_transport(v1::BLUETOOTH_TRANSPORT_LE);
        connect->set_wait(true);
        toHost(envelope);
    }
}

// The host stops waiting for the LE connections asked for (or for `only`).
void Controller::cancelWaits(std::optional<std::pair<uint8_t, uint64_t>> only) {
    Initiating& init = mInitiating;
    for (auto it = init.waiting.begin(); it != init.waiting.end();) {
        if (only && (it->second.first != only->first || it->second.second != only->second)) {
            ++it;
            continue;
        }
        v1::Envelope envelope;
        envelope.mutable_bluetooth_connect_cancel()->set_request_id(it->first);
        toHost(envelope);
        mPending.erase(it->first);
        it = init.waiting.erase(it);
    }
}

// ---- Commands ----

void Controller::command(const Bytes& packet, int64_t nowMs) {
    Reader in(packet);
    const uint16_t opcode = in.u16();
    const uint8_t length = in.u8();
    if (in.isShort() || in.remaining() < length) {
        status(kUnspecifiedError, opcode);
        return;
    }
    Reader params(packet.data() + 3, length);

    switch (opcode) {
        case op::RESET: {
            for (auto it = mLinks.begin(); it != mLinks.end();) {
                const uint16_t handle = it->first;
                ++it;
                dropLink(handle, kLocalHostTerminated, false);
            }
            mLinks.clear();
            mPending.clear();
            mIncoming.clear();
            mAcceptList.clear();
            mInitiating = Initiating{};
            const bool scanning = mLeScan || mInquiry;
            mLeScan = false;
            mInquiry = false;
            mScanEnable = 0;
            if (scanning) sendScan();
            complete(opcode, {kSuccess});
            // The stack starts anew: its GATT server has no services yet, and its Bluetooth app
            // hears which audio devices the host has connected.
            clearServed();
            tellHostAudio(true);
            return;
        }
        case op::READ_LOCAL_NAME: {
            Bytes out{kSuccess};
            putBytes(out, mLocalName.data(), mLocalName.size());
            complete(opcode, out);
            return;
        }
        case op::WRITE_LOCAL_NAME: {
            const Bytes name = params.bytes(248);
            std::copy(name.begin(), name.end(), mLocalName.begin());
            complete(opcode, {kSuccess});
            return;
        }
        case op::READ_LOCAL_VERSION_INFORMATION: {
            Bytes out{kSuccess, kVersion50};
            put16(out, 0);
            put8(out, kVersion50);
            put16(out, kManufacturer);
            put16(out, 0);
            complete(opcode, out);
            return;
        }
        case op::READ_LOCAL_SUPPORTED_COMMANDS: {
            Bytes out{kSuccess};
            Bytes bits(64, 0);
            for (uint16_t bit : op::kSupportedCommandBits) {
                bits[bit / 10] = static_cast<uint8_t>(bits[bit / 10] | (1u << (bit % 10)));
            }
            putBytes(out, bits);
            complete(opcode, out);
            return;
        }
        case op::READ_LOCAL_SUPPORTED_FEATURES: {
            Bytes out{kSuccess};
            put64(out, kFeatures);
            complete(opcode, out);
            return;
        }
        case op::READ_LOCAL_EXTENDED_FEATURES: {
            const uint8_t page = params.u8();
            Bytes out{kSuccess, page, 1};
            put64(out, page == 0 ? kFeatures : page == 1 ? kHostFeatures : 0);
            complete(opcode, out);
            return;
        }
        case op::READ_BUFFER_SIZE: {
            Bytes out{kSuccess};
            put16(out, kAclBufferLength);
            put8(out, 64);
            put16(out, kBuffers);
            put16(out, 0);
            complete(opcode, out);
            return;
        }
        case op::READ_BD_ADDR: {
            Bytes out{kSuccess};
            putAddress(out, mAddress);
            complete(opcode, out);
            return;
        }
        case op::LE_READ_BUFFER_SIZE_V1: {
            Bytes out{kSuccess};
            put16(out, kLeBufferLength);
            put8(out, kBuffers);
            complete(opcode, out);
            return;
        }
        case op::LE_READ_LOCAL_SUPPORTED_FEATURES: {
            Bytes out{kSuccess};
            put64(out, kLeFeatures);
            complete(opcode, out);
            return;
        }
        case op::LE_READ_SUPPORTED_STATES: {
            Bytes out{kSuccess};
            put64(out, kLeStates);
            complete(opcode, out);
            return;
        }
        case op::LE_READ_FILTER_ACCEPT_LIST_SIZE:
            complete(opcode, {kSuccess, 16});
            return;
        case op::READ_LE_HOST_SUPPORT:
            complete(opcode, {kSuccess, 1, 0});
            return;
        case op::READ_SIMPLE_PAIRING_MODE:
            complete(opcode, {kSuccess, 1});
            return;
        case op::LE_GET_VENDOR_CAPABILITIES: {
            if (!mPeripheral) {
                complete(opcode, {kUnknownCommand});
                return;
            }
            // Android's base capabilities: the advertising instances, and nothing offloaded
            // (no private address resolution, batched scans, filters or energy reports).
            Bytes out{kSuccess, kAdvertisingSets, 0};
            put16(out, 0);
            putBytes(out, Bytes{0, 0, 0, 0});
            complete(opcode, out);
            return;
        }
        case op::LE_MULTI_ADVT:
            multiAdvertising(params);
            return;
        case op::DSA_GATT_SERVICE:
            gattService(Bytes(packet.begin() + 3, packet.begin() + 3 + length));
            return;
        case op::LE_SET_ADVERTISING_PARAMETERS:
        case op::LE_SET_ADVERTISING_DATA:
        case op::LE_SET_SCAN_RESPONSE_DATA:
        case op::LE_SET_ADVERTISING_ENABLE:
            advertisingCommand(opcode, params);
            return;
        case op::READ_SCAN_ENABLE:
            complete(opcode, {kSuccess, mScanEnable});
            return;
        case op::WRITE_SCAN_ENABLE:
            mScanEnable = params.u8();
            complete(opcode, {kSuccess});
            mirrorHostConnections();
            return;
        case op::READ_PAGE_TIMEOUT: {
            Bytes out{kSuccess};
            put16(out, 0x2000);
            complete(opcode, out);
            return;
        }
        case op::READ_CONNECTION_ACCEPT_TIMEOUT: {
            Bytes out{kSuccess};
            put16(out, 0x1FA0);
            complete(opcode, out);
            return;
        }
        case op::READ_PAGE_SCAN_ACTIVITY:
        case op::READ_INQUIRY_SCAN_ACTIVITY: {
            Bytes out{kSuccess};
            put16(out, opcode == op::READ_PAGE_SCAN_ACTIVITY ? 0x0800 : 0x1000);
            put16(out, 0x0012);
            complete(opcode, out);
            return;
        }
        case op::READ_CLASS_OF_DEVICE: {
            Bytes out{kSuccess};
            put24(out, mClassOfDevice);
            complete(opcode, out);
            return;
        }
        case op::WRITE_CLASS_OF_DEVICE:
            mClassOfDevice = params.u24();
            complete(opcode, {kSuccess});
            return;
        case op::READ_VOICE_SETTING: {
            Bytes out{kSuccess};
            put16(out, 0x0060);
            complete(opcode, out);
            return;
        }
        case op::READ_INQUIRY_MODE:
            complete(opcode, {kSuccess, mInquiryMode});
            return;
        case op::WRITE_INQUIRY_MODE:
            mInquiryMode = params.u8();
            complete(opcode, {kSuccess});
            return;
        case op::READ_AUTHENTICATION_ENABLE:
        case op::READ_INQUIRY_SCAN_TYPE:
        case op::READ_PAGE_SCAN_TYPE:
        case op::READ_PIN_TYPE:
        case op::READ_INQUIRY_RESPONSE_TRANSMIT_POWER_LEVEL:
        case op::LE_READ_ADVERTISING_PHYSICAL_CHANNEL_TX_POWER:
            complete(opcode, {kSuccess, 0});
            return;
        case op::READ_NUMBER_OF_SUPPORTED_IAC:
            complete(opcode, {kSuccess, 1});
            return;
        case op::READ_CURRENT_IAC_LAP: {
            Bytes out{kSuccess, 1};
            put24(out, 0x9E8B33);
            complete(opcode, out);
            return;
        }
        case op::READ_EXTENDED_INQUIRY_RESPONSE: {
            Bytes out{kSuccess, 0};
            out.resize(out.size() + 240, 0);
            complete(opcode, out);
            return;
        }
        case op::READ_LOCAL_OOB_DATA: {
            Bytes out{kSuccess};
            putBytes(out, randomBytes(32));
            complete(opcode, out);
            return;
        }
        case op::READ_DEFAULT_LINK_POLICY_SETTINGS: {
            Bytes out{kSuccess};
            put16(out, 0);
            complete(opcode, out);
            return;
        }
        case op::READ_STORED_LINK_KEY: {
            Bytes out{kSuccess};
            put16(out, 0);
            put16(out, 0);
            complete(opcode, out);
            return;
        }
        case op::WRITE_STORED_LINK_KEY:
            complete(opcode, {kSuccess, 0});
            return;
        case op::DELETE_STORED_LINK_KEY: {
            Bytes out{kSuccess};
            put16(out, 0);
            complete(opcode, out);
            return;
        }
        case op::LE_RAND: {
            Bytes out{kSuccess};
            putBytes(out, randomBytes(8));
            complete(opcode, out);
            return;
        }
        case op::LE_ENCRYPT: {
            Block key{}, plain{};
            const Bytes k = params.bytes(16), p = params.bytes(16);
            std::copy(k.begin(), k.end(), key.begin());
            std::copy(p.begin(), p.end(), plain.begin());
            const Block cipher = securityE(key, plain);
            Bytes out{kSuccess};
            putBytes(out, cipher.data(), cipher.size());
            complete(opcode, out);
            return;
        }
        case op::LE_SET_RANDOM_ADDRESS:
            mRandomAddress = params.address();
            complete(opcode, {kSuccess});
            return;
        case op::HOST_NUMBER_OF_COMPLETED_PACKETS:
            // Answered by nothing, as on any controller.
            return;
        case op::SET_EVENT_MASK:
        case op::SET_EVENT_MASK_PAGE_2:
        case op::LE_SET_EVENT_MASK:
        case op::WRITE_LE_HOST_SUPPORT:
        case op::WRITE_SIMPLE_PAIRING_MODE:
        case op::WRITE_PAGE_TIMEOUT:
        case op::WRITE_CONNECTION_ACCEPT_TIMEOUT:
        case op::WRITE_PAGE_SCAN_ACTIVITY:
        case op::WRITE_INQUIRY_SCAN_ACTIVITY:
        case op::WRITE_AUTHENTICATION_ENABLE:
        case op::WRITE_VOICE_SETTING:
        case op::WRITE_CURRENT_IAC_LAP:
        case op::WRITE_INQUIRY_SCAN_TYPE:
        case op::WRITE_PAGE_SCAN_TYPE:
        case op::WRITE_EXTENDED_INQUIRY_RESPONSE:
        case op::WRITE_INQUIRY_TRANSMIT_POWER_LEVEL:
        case op::WRITE_PIN_TYPE:
        case op::WRITE_DEFAULT_LINK_POLICY_SETTINGS:
        case op::SET_EVENT_FILTER:
        case op::SET_CONTROLLER_TO_HOST_FLOW_CONTROL:
        case op::HOST_BUFFER_SIZE:
        case op::LE_SET_SCAN_PARAMETERS:
        case op::LE_SET_HOST_CHANNEL_CLASSIFICATION:
            // Settings of a radio the host owns: taken, and nothing changes.
            complete(opcode, {kSuccess});
            return;
        case op::LE_CLEAR_FILTER_ACCEPT_LIST:
            mAcceptList.clear();
            complete(opcode, {kSuccess});
            return;
        case op::LE_ADD_DEVICE_TO_FILTER_ACCEPT_LIST:
        case op::LE_REMOVE_DEVICE_FROM_FILTER_ACCEPT_LIST: {
            const uint8_t type = params.u8();
            const uint64_t address = params.address();
            const std::pair<uint8_t, uint64_t> entry{static_cast<uint8_t>(type & 1), address};
            if (opcode == op::LE_ADD_DEVICE_TO_FILTER_ACCEPT_LIST) {
                mAcceptList.insert(entry);
            } else {
                mAcceptList.erase(entry);
                if (mInitiating.active && mInitiating.acceptList) cancelWaits(entry);
            }
            complete(opcode, {kSuccess});
            initiate(nowMs);
            return;
        }
        case op::LE_SET_SCAN_ENABLE: {
            const bool enable = params.u8() != 0;
            mLeFilterDuplicates = params.u8() != 0;
            if (enable && !mLeScan) mReported.clear();
            const bool changed = enable != mLeScan;
            mLeScan = enable;
            complete(opcode, {kSuccess});
            if (changed) sendScan();
            return;
        }
        default:
            break;
    }

    const uint16_t group = opcode >> 10;
    if (group == 0x08) {
        leCommand(opcode, params, nowMs);
    } else if (opcode == op::INQUIRY || opcode == op::INQUIRY_CANCEL ||
               opcode == op::CREATE_CONNECTION || opcode == op::DISCONNECT ||
               opcode == op::CREATE_CONNECTION_CANCEL || opcode == op::ACCEPT_CONNECTION_REQUEST ||
               opcode == op::REJECT_CONNECTION_REQUEST || opcode == op::REMOTE_NAME_REQUEST ||
               opcode == op::REMOTE_NAME_REQUEST_CANCEL) {
        connectionCommand(opcode, params, nowMs);
    } else if (opcode == op::AUTHENTICATION_REQUESTED || opcode == op::SET_CONNECTION_ENCRYPTION ||
               opcode == op::LINK_KEY_REQUEST_REPLY || opcode == op::LINK_KEY_REQUEST_NEGATIVE_REPLY ||
               opcode == op::PIN_CODE_REQUEST_REPLY || opcode == op::PIN_CODE_REQUEST_NEGATIVE_REPLY ||
               opcode == op::IO_CAPABILITY_REQUEST_REPLY ||
               opcode == op::IO_CAPABILITY_REQUEST_NEGATIVE_REPLY ||
               opcode == op::USER_CONFIRMATION_REQUEST_REPLY ||
               opcode == op::USER_CONFIRMATION_REQUEST_NEGATIVE_REPLY ||
               opcode == op::USER_PASSKEY_REQUEST_REPLY ||
               opcode == op::USER_PASSKEY_REQUEST_NEGATIVE_REPLY ||
               opcode == op::REMOTE_OOB_DATA_REQUEST_NEGATIVE_REPLY) {
        securityCommand(opcode, params, nowMs);
    } else {
        handleCommand(opcode, params);
    }
}

// Commands about one connection, answered at once.
void Controller::handleCommand(uint16_t opcode, Reader& in) {
    const uint16_t handle = static_cast<uint16_t>(in.u16() & 0x0FFF);
    Link* found = link(handle);
    const uint8_t code = found ? kSuccess : kUnknownConnection;
    auto withHandle = [&](std::initializer_list<uint8_t> tail) {
        Bytes out{code};
        put16(out, handle);
        out.insert(out.end(), tail.begin(), tail.end());
        complete(opcode, out);
    };
    switch (opcode) {
        case op::READ_REMOTE_SUPPORTED_FEATURES:
        case op::READ_REMOTE_EXTENDED_FEATURES:
        case op::READ_REMOTE_VERSION_INFORMATION:
        case op::READ_CLOCK_OFFSET:
        case op::CHANGE_CONNECTION_PACKET_TYPE: {
            status(code, opcode);
            if (!found) return;
            Bytes out{kSuccess};
            put16(out, handle);
            if (opcode == op::READ_REMOTE_SUPPORTED_FEATURES) {
                put64(out, kRemoteFeatures);
                event(kRemoteFeaturesComplete, out);
            } else if (opcode == op::READ_REMOTE_EXTENDED_FEATURES) {
                const uint8_t page = in.u8();
                put8(out, page);
                put8(out, 1);
                put64(out, page == 0 ? kRemoteFeatures : page == 1 ? 0x01 : 0);
                event(kRemoteExtendedFeaturesComplete, out);
            } else if (opcode == op::READ_REMOTE_VERSION_INFORMATION) {
                put8(out, kVersion50);
                put16(out, kManufacturer);
                put16(out, 0);
                event(kRemoteVersionComplete, out);
            } else if (opcode == op::READ_CLOCK_OFFSET) {
                put16(out, 0);
                event(kClockOffsetComplete, out);
            } else {
                put16(out, in.u16());
                event(kPacketTypeChanged, out);
            }
            return;
        }
        case op::ROLE_DISCOVERY:
            withHandle({0x00});
            return;
        case op::READ_LINK_POLICY_SETTINGS:
        case op::READ_FAILED_CONTACT_COUNTER:
        case op::READ_AUTOMATIC_FLUSH_TIMEOUT:
            withHandle({0x00, 0x00});
            return;
        case op::READ_LINK_SUPERVISION_TIMEOUT:
            withHandle({0x00, 0x7D});
            return;
        case op::READ_TRANSMIT_POWER_LEVEL:
            withHandle({0x00});
            return;
        case op::READ_LINK_QUALITY:
            withHandle({0xFF});
            return;
        case op::READ_RSSI:
            withHandle({static_cast<uint8_t>(-50)});
            return;
        case op::READ_ENCRYPTION_KEY_SIZE:
            withHandle({16});
            return;
        case op::READ_AFH_CHANNEL_MAP:
            withHandle({0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F});
            return;
        case op::READ_CLOCK:
            withHandle({0, 0, 0, 0, 0, 0});
            return;
        case op::WRITE_LINK_POLICY_SETTINGS:
        case op::WRITE_AUTOMATIC_FLUSH_TIMEOUT:
        case op::WRITE_LINK_SUPERVISION_TIMEOUT:
        case op::FLUSH:
        case op::SNIFF_SUBRATING:
        case op::RESET_FAILED_CONTACT_COUNTER:
            withHandle({});
            return;
        default:
            // Anything else this controller does not do.
            complete(opcode, {kUnknownCommand});
            return;
    }
}

void Controller::connectionCommand(uint16_t opcode, Reader& in, int64_t nowMs) {
    switch (opcode) {
        case op::INQUIRY: {
            in.skip(3);  // the access code
            const uint8_t length = in.u8();
            if (mInquiry) {
                status(kCommandDisallowed, opcode);
                return;
            }
            status(kSuccess, opcode);
            mInquiry = true;
            mInquiryFound.clear();
            mInquiryEndMs = nowMs + static_cast<int64_t>(std::max<uint8_t>(length, 1)) * 1280;
            if (mRadioOn) {
                sendScan();
            }
            return;
        }
        case op::INQUIRY_CANCEL:
            complete(opcode, {kSuccess});
            endInquiry(false);
            return;
        case op::CREATE_CONNECTION: {
            const uint64_t address = in.address();
            if (linkTo(address, false) != nullptr) {
                status(kCommandDisallowed, opcode);
                return;
            }
            status(kSuccess, opcode);
            if (!mRadioOn) {
                connectionComplete(kPageTimeout, address, 0);
                return;
            }
            mCancelledConnects.erase(address);
            v1::Envelope envelope;
            auto* connect = envelope.mutable_bluetooth_connect();
            connect->set_request_id(
                request({Pending::Kind::ClassicConnect, 0, address, 0, 0, 0, 0}, nowMs));
            connect->set_address(address);
            connect->set_address_type(v1::BLUETOOTH_ADDRESS_TYPE_PUBLIC);
            connect->set_transport(v1::BLUETOOTH_TRANSPORT_CLASSIC);
            toHost(envelope);
            return;
        }
        case op::CREATE_CONNECTION_CANCEL: {
            const uint64_t address = in.address();
            Bytes out{kSuccess};
            putAddress(out, address);
            complete(opcode, out);
            bool pending = false;
            for (auto it = mPending.begin(); it != mPending.end();) {
                if (it->second.kind == Pending::Kind::ClassicConnect && it->second.address == address &&
                    it->second.handle == 0) {
                    it = mPending.erase(it);
                    pending = true;
                } else {
                    ++it;
                }
            }
            if (pending) connectionComplete(kUnknownConnection, address, 0);
            return;
        }
        case op::DISCONNECT: {
            const uint16_t handle = static_cast<uint16_t>(in.u16() & 0x0FFF);
            if (link(handle) == nullptr) {
                status(kUnknownConnection, opcode);
                return;
            }
            status(kSuccess, opcode);
            dropLink(handle, kLocalHostTerminated, true);
            return;
        }
        case op::ACCEPT_CONNECTION_REQUEST: {
            const uint64_t address = in.address();
            if (mIncoming.erase(address) == 0) {
                status(kUnknownConnection, opcode);
                return;
            }
            status(kSuccess, opcode);
            v1::Envelope envelope;
            auto* connect = envelope.mutable_bluetooth_connect();
            Pending pending{Pending::Kind::ClassicConnect, 0, address, 1, 0, 0, 0};
            connect->set_request_id(request(pending, nowMs));
            connect->set_address(address);
            connect->set_address_type(v1::BLUETOOTH_ADDRESS_TYPE_PUBLIC);
            connect->set_transport(v1::BLUETOOTH_TRANSPORT_CLASSIC);
            toHost(envelope);
            return;
        }
        case op::REJECT_CONNECTION_REQUEST: {
            const uint64_t address = in.address();
            const uint8_t reason = in.u8();
            if (mIncoming.erase(address) == 0) {
                status(kUnknownConnection, opcode);
                return;
            }
            status(kSuccess, opcode);
            connectionComplete(reason, address, 0);
            return;
        }
        case op::REMOTE_NAME_REQUEST: {
            const uint64_t address = in.address();
            status(kSuccess, opcode);
            const std::string known = nameOf(address);
            if (!known.empty() || !mRadioOn) {
                Bytes out{known.empty() ? kPageTimeout : kSuccess};
                putAddress(out, address);
                putBytes(out, name248(known));
                event(kRemoteNameComplete, out);
                return;
            }
            v1::Envelope envelope;
            auto* asked = envelope.mutable_bluetooth_name_request();
            asked->set_request_id(request({Pending::Kind::Name, 0, address, 0, 0, 0, 0}, nowMs));
            asked->set_address(address);
            toHost(envelope);
            return;
        }
        case op::REMOTE_NAME_REQUEST_CANCEL: {
            const uint64_t address = in.address();
            Bytes out{kSuccess};
            putAddress(out, address);
            complete(opcode, out);
            for (auto it = mPending.begin(); it != mPending.end();) {
                if (it->second.kind == Pending::Kind::Name && it->second.address == address) {
                    it = mPending.erase(it);
                    Bytes done{kUnknownConnection};
                    putAddress(done, address);
                    putBytes(done, name248(""));
                    event(kRemoteNameComplete, done);
                } else {
                    ++it;
                }
            }
            return;
        }
        default:
            complete(opcode, {kUnknownCommand});
            return;
    }
}

// BR/EDR authentication. The host pairs with the device first, with its own prompt; Android's
// side then completes as secure simple pairing with the "just works" model, and the controller
// hands the stack a key of its own for the device, which only this controller ever checks.
void Controller::securityCommand(uint16_t opcode, Reader& in, int64_t nowMs) {
    if (opcode == op::AUTHENTICATION_REQUESTED || opcode == op::SET_CONNECTION_ENCRYPTION) {
        const uint16_t handle = static_cast<uint16_t>(in.u16() & 0x0FFF);
        Link* found = link(handle);
        if (found == nullptr) {
            status(kUnknownConnection, opcode);
            return;
        }
        status(kSuccess, opcode);
        if (opcode == op::SET_CONNECTION_ENCRYPTION) {
            const uint8_t enable = in.u8();
            Bytes out{kSuccess};
            put16(out, handle);
            put8(out, enable ? 1 : 0);
            event(kEncryptionChange, out);
            return;
        }
        found->authenticating = true;
        Bytes out;
        putAddress(out, found->address);
        event(kLinkKeyRequest, out);
        return;
    }

    const uint64_t address = in.address();
    Bytes answer{kSuccess};
    putAddress(answer, address);
    complete(opcode, answer);
    Link* found = linkTo(address, false);
    if (found == nullptr || !found->authenticating) return;
    auto finish = [&](uint8_t code) {
        found->authenticating = false;
        Bytes out{code};
        put16(out, found->handle);
        event(kAuthenticationComplete, out);
    };

    switch (opcode) {
        case op::LINK_KEY_REQUEST_REPLY:
            // The stack has a key from an earlier pairing: the device takes it.
            finish(kSuccess);
            return;
        case op::LINK_KEY_REQUEST_NEGATIVE_REPLY: {
            // A new pairing: the host pairs first.
            v1::Envelope envelope;
            auto* pair = envelope.mutable_bluetooth_pair();
            pair->set_request_id(request({Pending::Kind::Pair, found->handle, address, 0, 0, 0, 0}, nowMs));
            pair->set_address(address);
            pair->set_address_type(v1::BLUETOOTH_ADDRESS_TYPE_PUBLIC);
            pair->set_transport(v1::BLUETOOTH_TRANSPORT_CLASSIC);
            toHost(envelope);
            return;
        }
        case op::IO_CAPABILITY_REQUEST_REPLY: {
            // The device has no display and no keyboard: "just works".
            Bytes out;
            putAddress(out, address);
            put8(out, 0x03);  // NoInputNoOutput
            put8(out, 0x00);  // no out-of-band data
            put8(out, 0x04);  // general bonding, no protection from a man in the middle
            event(kIoCapabilityResponse, out);
            Bytes confirm;
            putAddress(confirm, address);
            put32(confirm, 0);
            event(kUserConfirmationRequest, confirm);
            return;
        }
        case op::USER_CONFIRMATION_REQUEST_REPLY:
        case op::USER_PASSKEY_REQUEST_REPLY: {
            Bytes done{kSuccess};
            putAddress(done, address);
            event(kSimplePairingComplete, done);
            Bytes key;
            putAddress(key, address);
            putBytes(key, randomBytes(16));
            put8(key, 0x04);  // an unauthenticated combination key (P-192)
            event(kLinkKeyNotification, key);
            finish(kSuccess);
            return;
        }
        case op::PIN_CODE_REQUEST_REPLY:
        case op::PIN_CODE_REQUEST_NEGATIVE_REPLY:
        case op::IO_CAPABILITY_REQUEST_NEGATIVE_REPLY:
        case op::USER_CONFIRMATION_REQUEST_NEGATIVE_REPLY:
        case op::USER_PASSKEY_REQUEST_NEGATIVE_REPLY:
        case op::REMOTE_OOB_DATA_REQUEST_NEGATIVE_REPLY: {
            Bytes done{kAuthenticationFailure};
            putAddress(done, address);
            event(kSimplePairingComplete, done);
            finish(kAuthenticationFailure);
            return;
        }
        default:
            return;
    }
}

void Controller::leCommand(uint16_t opcode, Reader& in, int64_t nowMs) {
    switch (opcode) {
        case op::LE_CREATE_CONNECTION: {
            in.skip(4);  // scan interval and window
            const uint8_t filter = in.u8();
            const uint8_t peerType = in.u8();
            const uint64_t peer = in.address();
            const uint8_t ownType = in.u8();
            in.skip(4);  // the connection interval's bounds
            const uint16_t latency = in.u16();
            const uint16_t timeout = in.u16();
            if (mInitiating.active) {
                status(kCommandDisallowed, opcode);
                return;
            }
            status(kSuccess, opcode);
            mInitiating = Initiating{};
            mInitiating.active = true;
            mInitiating.acceptList = filter != 0;
            mInitiating.peer = peer;
            mInitiating.peerType = static_cast<uint8_t>(peerType & 1);
            mInitiating.ownType = ownType;
            mInitiating.latency = latency;
            mInitiating.timeout = timeout;
            initiate(nowMs);
            return;
        }
        case op::LE_CREATE_CONNECTION_CANCEL: {
            if (!mInitiating.active) {
                complete(opcode, {kCommandDisallowed});
                return;
            }
            complete(opcode, {kSuccess});
            cancelWaits();
            for (auto it = mPending.begin(); it != mPending.end();) {
                it = it->second.kind == Pending::Kind::LeConnect ? mPending.erase(it) : std::next(it);
            }
            mInitiating = Initiating{};
            leConnectionComplete(kUnknownConnection, nullptr, 0, 0);
            return;
        }
        case op::LE_CONNECTION_UPDATE: {
            const uint16_t handle = static_cast<uint16_t>(in.u16() & 0x0FFF);
            in.u16();
            const uint16_t maximum = in.u16();
            const uint16_t latency = in.u16();
            const uint16_t timeout = in.u16();
            Link* updated = link(handle);
            if (updated == nullptr) {
                status(kUnknownConnection, opcode);
                return;
            }
            status(kSuccess, opcode);
            // An app's requestConnectionPriority: the host asks its own Bluetooth for the
            // nearest parameters it offers.
            if (updated->le && !updated->peripheral && updated->hostLink != 0) {
                v1::Envelope envelope;
                auto* parameters = envelope.mutable_bluetooth_link_parameters();
                parameters->set_link(updated->hostLink);
                parameters->set_interval_max(maximum);
                parameters->set_latency(latency);
                parameters->set_timeout(timeout);
                toHost(envelope);
            }
            Bytes out{kSuccess};
            put16(out, handle);
            put16(out, maximum);
            put16(out, latency);
            put16(out, timeout);
            leMeta(kLeConnectionUpdateComplete, out);
            return;
        }
        case op::LE_READ_REMOTE_FEATURES: {
            const uint16_t handle = static_cast<uint16_t>(in.u16() & 0x0FFF);
            if (link(handle) == nullptr) {
                status(kUnknownConnection, opcode);
                return;
            }
            status(kSuccess, opcode);
            Bytes out{kSuccess};
            put16(out, handle);
            put64(out, kLeFeatures);
            leMeta(kLeRemoteFeaturesComplete, out);
            return;
        }
        case op::LE_START_ENCRYPTION: {
            const uint16_t handle = static_cast<uint16_t>(in.u16() & 0x0FFF);
            Link* found = link(handle);
            if (found == nullptr) {
                status(kUnknownConnection, opcode);
                return;
            }
            status(kSuccess, opcode);
            Bytes out{kSuccess};
            put16(out, handle);
            put8(out, 1);
            event(kEncryptionChange, out);
            smpEncrypted(*found);
            return;
        }
        case op::LE_READ_CHANNEL_MAP: {
            const uint16_t handle = static_cast<uint16_t>(in.u16() & 0x0FFF);
            Bytes out{link(handle) ? kSuccess : kUnknownConnection};
            put16(out, handle);
            putBytes(out, Bytes{0xFF, 0xFF, 0xFF, 0xFF, 0x1F});
            complete(opcode, out);
            return;
        }
        case op::LE_LONG_TERM_KEY_REQUEST_REPLY:
        case op::LE_LONG_TERM_KEY_REQUEST_NEGATIVE_REPLY:
        case op::LE_REMOTE_CONNECTION_PARAMETER_REQUEST_REPLY:
        case op::LE_REMOTE_CONNECTION_PARAMETER_REQUEST_NEGATIVE_REPLY: {
            const uint16_t handle = static_cast<uint16_t>(in.u16() & 0x0FFF);
            Link* found = link(handle);
            Bytes out{found ? kSuccess : kUnknownConnection};
            put16(out, handle);
            complete(opcode, out);
            // The stack answered the key request of a remote central this side plays: the
            // link is encrypted with the key it gave, or stays as it was without one.
            if (found != nullptr && found->peripheral && found->keyAsked &&
                (opcode == op::LE_LONG_TERM_KEY_REQUEST_REPLY ||
                 opcode == op::LE_LONG_TERM_KEY_REQUEST_NEGATIVE_REPLY)) {
                keyAnswered(*found, opcode == op::LE_LONG_TERM_KEY_REQUEST_REPLY, nowMs);
            }
            return;
        }
        default:
            complete(opcode, {kUnknownCommand});
            return;
    }
}

// ---- ACL from the stack ----

void Controller::acl(const Bytes& packet, int64_t nowMs) {
    Reader in(packet);
    const uint16_t header = in.u16();
    const uint16_t length = in.u16();
    const uint16_t handle = header & 0x0FFF;
    const uint8_t boundary = static_cast<uint8_t>((header >> 12) & 0x3);
    if (in.isShort() || in.remaining() < length) return;
    // The buffer is free again as soon as the packet is taken.
    Bytes done{1};
    put16(done, handle);
    put16(done, 1);
    event(kCompletedPackets, done);

    Link* found = link(handle);
    if (found == nullptr) return;
    const Bytes data = in.bytes(length);
    if (boundary == 0x1) {
        found->reassembly.insert(found->reassembly.end(), data.begin(), data.end());
    } else {
        found->reassembly = data;
    }
    // A whole L2CAP frame: its length field and the four header octets.
    while (found->reassembly.size() >= 4) {
        const size_t frame = 4 + static_cast<size_t>(found->reassembly[0] | (found->reassembly[1] << 8));
        if (found->reassembly.size() < frame) break;
        const Bytes whole(found->reassembly.begin(), found->reassembly.begin() + static_cast<ptrdiff_t>(frame));
        found->reassembly.erase(found->reassembly.begin(), found->reassembly.begin() + static_cast<ptrdiff_t>(frame));
        l2capFrame(*found, whole, nowMs);
        found = link(handle);
        if (found == nullptr) return;
    }
}

// ---- The host ----

void Controller::hostMessage(const v1::Envelope& envelope, int64_t nowMs) {
    switch (envelope.body_case()) {
        case v1::Envelope::kHostBluetoothAdapter:
            adapter(envelope.host_bluetooth_adapter(), nowMs);
            return;
        case v1::Envelope::kBluetoothCentralRequest:
            centralRequest(envelope.bluetooth_central_request(), nowMs);
            return;
        case v1::Envelope::kBluetoothCentralGone:
            centralGone(envelope.bluetooth_central_gone().central());
            return;
        case v1::Envelope::kBluetoothServerNotified:
            serverNotified(envelope.bluetooth_server_notified());
            return;
        case v1::Envelope::kBluetoothAdvertisement:
            advertisement(envelope.bluetooth_advertisement(), nowMs);
            return;
        case v1::Envelope::kBluetoothFound:
            found(envelope.bluetooth_found());
            return;
        case v1::Envelope::kBluetoothConnected:
            connected(envelope.bluetooth_connected());
            initiate(nowMs);
            return;
        case v1::Envelope::kBluetoothLinkLost:
            linkLost(envelope.bluetooth_link_lost().link());
            return;
        case v1::Envelope::kBluetoothGattResult:
            gattResult(envelope.bluetooth_gatt_result());
            return;
        case v1::Envelope::kBluetoothGattValue:
            gattValue(envelope.bluetooth_gatt_value());
            return;
        case v1::Envelope::kBluetoothRfcommOpened:
            rfcommOpened(envelope.bluetooth_rfcomm_opened());
            return;
        case v1::Envelope::kBluetoothRfcommData:
            rfcommData(envelope.bluetooth_rfcomm_data());
            return;
        case v1::Envelope::kBluetoothRfcommClose:
            rfcommClosed(envelope.bluetooth_rfcomm_close().stream());
            return;
        case v1::Envelope::kBluetoothPaired:
            paired(envelope.bluetooth_paired());
            return;
        case v1::Envelope::kBluetoothName:
            name(envelope.bluetooth_name());
            return;
        default:
            return;
    }
}

void Controller::adapter(const v1::HostBluetoothAdapter& state, int64_t nowMs) {
    const bool wasOn = mRadioOn;
    mAdapterKnown = true;
    mRadioOn = state.radio() == v1::BLUETOOTH_RADIO_ON;
    mPeripheral = mRadioOn && state.peripheral();
    if (mRadioOn && state.address() != 0) {
        // The stack reads the address once, as it starts; one the host gives later than that is
        // kept for the next start.
        mAddress = state.address() & 0xFFFF'FFFF'FFFFull;
    }
    mPaired.clear();
    for (const auto& device : state.paired()) {
        HostDevice paired;
        paired.address = device.address() & 0xFFFF'FFFF'FFFFull;
        paired.addressType = typeOf(device.address_type());
        paired.name = device.name();
        paired.classOfDevice = device.class_of_device() & 0xFFFFFF;
        paired.paired = device.paired();
        paired.connected = device.connected();
        paired.classic = device.classic();
        paired.le = device.le();
        mPaired.push_back(paired);
    }
    if (wasOn && !mRadioOn) {
        // The host's radio went off: everything on it ends.
        std::vector<uint16_t> handles;
        for (const auto& [handle, link] : mLinks) handles.push_back(handle);
        for (uint16_t handle : handles) dropLink(handle, kRemoteUserTerminated, true);
        endInquiry(true);
        // The host let go of what it waited for: nothing of it will be answered.
        for (const auto& [id, target] : mInitiating.waiting) mPending.erase(id);
        mInitiating.waiting.clear();
        mInitiating.failed.clear();
    }
    if (!wasOn && mRadioOn) {
        if (mLeScan || mInquiry) sendScan();
        initiate(nowMs);
        // The database the stack serves is published again, before what it advertises goes on
        // the air again.
        if (!mServed.empty()) tellServe();
        for (const auto& [number, set] : mSets) {
            if (set.enabled) tellAdvertise(number);
        }
    }
    mirrorHostConnections();
    // The stack's Bluetooth app hears of the host's audio devices as they come and go.
    if (mOpen) tellHostAudio(false);
}

void Controller::advertisement(const v1::BluetoothAdvertisement& heard, int64_t nowMs) {
    const uint64_t address = heard.address() & 0xFFFF'FFFF'FFFFull;
    const uint8_t type = typeOf(heard.address_type());
    // A device the stack waits to connect to that the host could not wait for, heard
    // advertising: asked for again at once.
    if (mInitiating.active && mInitiating.failed.count(address) != 0) {
        const bool wanted = mInitiating.acceptList ? mAcceptList.count({type, address}) != 0
                                                    : mInitiating.peer == address;
        if (wanted) {
            mInitiating.failed.erase(address);
            initiate(nowMs);
        }
    }
    if (!mLeScan) return;
    const std::string& data = heard.data();
    if (data.size() > 31) return;
    if (mLeFilterDuplicates && !mReported.insert({address, heard.scan_response()}).second) return;
    uint8_t kind = 0x03;  // not connectable
    if (heard.scan_response()) {
        kind = 0x04;
    } else if (heard.connectable()) {
        kind = 0x00;
    }
    Bytes out{1, kind, type};
    putAddress(out, address);
    put8(out, static_cast<uint8_t>(data.size()));
    out.insert(out.end(), data.begin(), data.end());
    put8(out, static_cast<uint8_t>(static_cast<int8_t>(std::clamp(heard.rssi(), -127, 20))));
    leMeta(kLeAdvertisingReport, out);
}

void Controller::found(const v1::BluetoothFound& found) {
    if (!mInquiry || !found.has_device()) return;
    const auto& device = found.device();
    const uint64_t address = device.address() & 0xFFFF'FFFF'FFFFull;
    if (!device.name().empty()) mNames[address] = device.name();
    mClasses[address] = device.class_of_device() & 0xFFFFFF;
    if (!mInquiryFound.insert(address).second) return;
    const int8_t rssi = static_cast<int8_t>(std::clamp(found.rssi(), -127, 20));
    Bytes out{1};
    putAddress(out, address);
    put8(out, 0x01);  // page scan repetition mode R1
    if (mInquiryMode == 2) {
        put8(out, 0);
        put24(out, device.class_of_device());
        put16(out, 0);
        put8(out, static_cast<uint8_t>(rssi));
        putBytes(out, eirWithName(device.name()));
        event(kExtendedInquiryResult, out);
    } else if (mInquiryMode == 1) {
        put8(out, 0);
        put24(out, device.class_of_device());
        put16(out, 0);
        put8(out, static_cast<uint8_t>(rssi));
        event(kInquiryResultWithRssi, out);
    } else {
        put16(out, 0);
        put24(out, device.class_of_device());
        put16(out, 0);
        event(kInquiryResult, out);
    }
}

void Controller::connected(const v1::BluetoothConnected& answer) {
    const uint32_t id = answer.request_id();
    auto pending = mPending.find(id);
    if (pending == mPending.end()) {
        // Too late: the stack gave up on it. The host lets it go.
        if (answer.outcome() == v1::BLUETOOTH_OUTCOME_OK) {
            v1::Envelope envelope;
            envelope.mutable_bluetooth_disconnect()->set_link(answer.link());
            toHost(envelope);
        }
        return;
    }
    const Pending asked = pending->second;
    mPending.erase(pending);
    const bool ok = answer.outcome() == v1::BLUETOOTH_OUTCOME_OK;
    if (!answer.name().empty()) mNames[asked.address] = answer.name();

    if (asked.kind == Pending::Kind::LeConnect) {
        const bool wanted = mInitiating.active && mInitiating.waiting.erase(id) != 0;
        if (!ok) {
            if (mInitiating.active) mInitiating.failed.insert(asked.address);
            return;
        }
        if (!wanted) {
            v1::Envelope envelope;
            envelope.mutable_bluetooth_disconnect()->set_link(answer.link());
            toHost(envelope);
            return;
        }
        // One device came: the host stops waiting for the others.
        cancelWaits();
        Link& made = addLink(asked.address, true);
        made.peerType = asked.tag;
        made.ownType = mInitiating.ownType;
        made.ownAddress = (mInitiating.ownType & 1) ? mRandomAddress : mAddress;
        made.hostLink = answer.link();
        for (const auto& from : answer.attributes()) {
            Attribute attribute;
            attribute.handle = static_cast<uint16_t>(from.handle());
            attribute.kind = from.kind();
            attribute.uuid.assign(from.uuid().rbegin(), from.uuid().rend());
            attribute.uuid.resize(16, 0);
            attribute.properties = static_cast<uint8_t>(from.properties());
            attribute.endHandle = static_cast<uint16_t>(from.end_handle());
            attribute.valueHandle = static_cast<uint16_t>(from.value_handle());
            made.attributes.push_back(attribute);
        }
        std::sort(made.attributes.begin(), made.attributes.end(),
                  [](const Attribute& a, const Attribute& b) { return a.handle < b.handle; });
        mInitiating = Initiating{};
        leConnectionComplete(kSuccess, &made, made.address, made.peerType);
        return;
    }

    // BR/EDR. A connection Android asked for that the host cannot make never happens; one the
    // host made itself (accepted from the device) happens anyway, without services.
    const bool accepted = asked.tag == 1;
    if (!ok && !accepted) {
        if (mCancelledConnects.erase(asked.address) == 0) {
            connectionComplete(kPageTimeout, asked.address, 0);
        }
        return;
    }
    Link& made = addLink(asked.address, false);
    made.mirrored = accepted;
    if (ok) {
        made.hostLink = answer.link();
        for (const auto& from : answer.services()) {
            Service service;
            service.uuid.assign(from.uuid().rbegin(), from.uuid().rend());
            service.uuid.resize(16, 0);
            service.name = from.name();
            service.channel = static_cast<uint8_t>(from.channel() <= 30 ? from.channel() : 0);
            made.services.push_back(service);
        }
    }
    connectionComplete(kSuccess, made.address, made.handle);
}

void Controller::linkLost(uint32_t hostLink) {
    for (auto& [handle, link] : mLinks) {
        if (link.hostLink == hostLink) {
            link.hostLink = 0;
            dropLink(handle, kRemoteUserTerminated, true);
            return;
        }
    }
}

void Controller::paired(const v1::BluetoothPaired& answer) {
    auto pending = mPending.find(answer.request_id());
    if (pending == mPending.end()) return;
    const Pending asked = pending->second;
    mPending.erase(pending);
    Link* found = link(asked.handle);
    if (found == nullptr) return;
    const bool ok = answer.outcome() == v1::BLUETOOTH_OUTCOME_OK;
    if (found->le) {
        smpPaired(*found, ok);
        return;
    }
    if (!ok) {
        found->authenticating = false;
        Bytes out{kPairingNotAllowed};
        put16(out, found->handle);
        event(kAuthenticationComplete, out);
        return;
    }
    Bytes out;
    putAddress(out, found->address);
    event(kIoCapabilityRequest, out);
}

void Controller::name(const v1::BluetoothName& answer) {
    auto pending = mPending.find(answer.request_id());
    if (pending == mPending.end()) return;
    const uint64_t address = pending->second.address;
    mPending.erase(pending);
    const bool ok = answer.outcome() == v1::BLUETOOTH_OUTCOME_OK;
    if (ok) mNames[address] = answer.name();
    Bytes out{ok ? kSuccess : kPageTimeout};
    putAddress(out, address);
    putBytes(out, name248(ok ? answer.name() : std::string()));
    event(kRemoteNameComplete, out);
}

// ---- Time ----

void Controller::tick(int64_t nowMs) {
    if (mInquiry && nowMs >= mInquiryEndMs) {
        endInquiry(true);
    }
    // A pairing or encryption the stack never finished: the central's requests go on with the
    // protection the link has.
    std::vector<uint16_t> unsecured;
    for (const auto& [handle, link] : mLinks) {
        if (link.securing && nowMs - link.securingSinceMs >= kSecuringTimeoutMs) unsecured.push_back(handle);
    }
    for (uint16_t handle : unsecured) {
        Link* found = link(handle);
        if (found == nullptr) continue;
        found->central = CentralPairing{};
        found->keyAsked = false;
        securityDone(*found, nowMs);
    }
    std::vector<uint32_t> expired;
    for (const auto& [id, pending] : mPending) {
        if (!pending.wait && nowMs - pending.sentMs >= kHostTimeoutMs) expired.push_back(id);
    }
    for (uint32_t id : expired) {
        const Pending asked = mPending[id];
        // Answered as the host's failure would be.
        switch (asked.kind) {
            case Pending::Kind::ClassicConnect: {
                v1::BluetoothConnected failed;
                failed.set_request_id(id);
                failed.set_outcome(v1::BLUETOOTH_OUTCOME_UNREACHABLE);
                connected(failed);
                break;
            }
            case Pending::Kind::LeConnect: {
                v1::BluetoothConnected failed;
                failed.set_request_id(id);
                failed.set_outcome(v1::BLUETOOTH_OUTCOME_UNREACHABLE);
                connected(failed);
                break;
            }
            case Pending::Kind::Gatt: {
                v1::BluetoothGattResult failed;
                failed.set_request_id(id);
                failed.set_outcome(v1::BLUETOOTH_OUTCOME_UNREACHABLE);
                gattResult(failed);
                break;
            }
            case Pending::Kind::Rfcomm: {
                v1::BluetoothRfcommOpened failed;
                failed.set_request_id(id);
                failed.set_outcome(v1::BLUETOOTH_OUTCOME_UNREACHABLE);
                rfcommOpened(failed);
                break;
            }
            case Pending::Kind::Pair: {
                v1::BluetoothPaired failed;
                failed.set_request_id(id);
                failed.set_outcome(v1::BLUETOOTH_OUTCOME_UNREACHABLE);
                paired(failed);
                break;
            }
            case Pending::Kind::Name: {
                v1::BluetoothName failed;
                failed.set_request_id(id);
                failed.set_outcome(v1::BLUETOOTH_OUTCOME_UNREACHABLE);
                name(failed);
                break;
            }
        }
        mPending.erase(id);
    }
}

int64_t Controller::nextDeadline() const {
    int64_t next = -1;
    auto sooner = [&](int64_t at) {
        if (next < 0 || at < next) next = at;
    };
    if (mOpen && !mAdapterKnown) sooner(mOpenedMs + kAdapterWaitMs);
    if (mInquiry) sooner(mInquiryEndMs);
    for (const auto& [id, pending] : mPending) {
        if (!pending.wait) sooner(pending.sentMs + kHostTimeoutMs);
    }
    for (const auto& [handle, link] : mLinks) {
        if (link.securing) sooner(link.securingSinceMs + kSecuringTimeoutMs);
    }
    return next;
}

}  // namespace dsa::bluetooth
