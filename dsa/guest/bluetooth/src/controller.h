// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The virtual Bluetooth controller behind the guest's Bluetooth HAL.
//
// Android's Bluetooth stack talks HCI to a controller. This one has no radio: it answers the
// stack itself, and turns what the stack asks of the radio into control messages for the host
// (scan, connect, read and write a GATT attribute, open an RFCOMM connection, pair, look up a
// name), whose answers it turns back into HCI events and ACL data. Over each connection it plays
// the remote device's side of the protocols the stack speaks: L2CAP signalling, ATT (from the
// GATT database the host read from the device), SMP (LE legacy pairing, after the host paired),
// SDP (from the device's RFCOMM services) and RFCOMM (each channel an RFCOMM connection on the
// host). Pairing goes through the host, which pairs with its own prompt; Android's side then
// completes with a key of the controller's own, which only this controller ever checks.
//
// Nothing here needs binder or a clock of its own: the service feeds it packets, host messages
// and the time, and takes what it has to send, so the rules build and run on any machine.

#pragma once

#include <array>
#include <cstdint>
#include <deque>
#include <map>
#include <optional>
#include <set>
#include <string>
#include <vector>

#include "aes.h"
#include "bytes.h"
#include "control.pb.h"

namespace dsa::bluetooth {

namespace v1 = ::dsa::control::v1;

// Something the controller sends: an HCI event or ACL packet to the stack, or a control
// frame (one encoded Envelope) to the host.
struct Outgoing {
    enum class Kind { Event, Acl, Host };
    Kind kind;
    Bytes bytes;
};

// A device the host knows, as its adapter message lists it.
struct HostDevice {
    uint64_t address = 0;
    uint8_t addressType = 0;  // 0 public, 1 random
    std::string name;
    uint32_t classOfDevice = 0;
    bool paired = false;
    bool connected = false;
    bool classic = false;
    bool le = false;
};

// An attribute of a device's GATT database, as the host numbered it.
struct Attribute {
    uint16_t handle = 0;
    v1::BluetoothGattKind kind = v1::BLUETOOTH_GATT_KIND_UNSPECIFIED;
    Bytes uuid;  // 16 octets, least significant first, as ATT carries them
    uint8_t properties = 0;
    uint16_t endHandle = 0;
    uint16_t valueHandle = 0;
};

// An RFCOMM service of a BR/EDR device.
struct Service {
    Bytes uuid;  // 16 octets, least significant first
    std::string name;
    uint8_t channel = 0;  // 0: listed, but not to be opened from the guest
};

// One L2CAP channel the stack opened to the device.
struct Channel {
    uint16_t localCid = 0;
    uint16_t remoteCid = 0;
    uint16_t psm = 0;
    uint16_t remoteMtu = 672;
    bool configured = false;
};

// One RFCOMM data link connection.
struct Dlc {
    uint8_t dlci = 0;
    uint32_t stream = 0;      // the host's RFCOMM connection, once open
    uint16_t frameSize = 127;  // N1
    bool creditFlow = false;
    int ourCredits = 0;    // frames the stack may still send us
    int theirCredits = 0;  // frames we may still send the stack
    std::deque<Bytes> waiting;  // data from the host waiting for credits
    bool open = false;
};

// What is under way in an LE legacy pairing the stack started.
struct Smp {
    enum class State { Idle, WaitingForHost, WaitingForConfirm, WaitingForRandom, WaitingForEncryption, Done };
    State state = State::Idle;
    std::array<uint8_t, 7> preq{};
    std::array<uint8_t, 7> pres{};
    Block srand{};
    uint8_t responderKeys = 0;
};

// A connection the stack has to a device.
struct Link {
    uint16_t handle = 0;
    uint64_t address = 0;
    bool le = false;
    uint8_t peerType = 0;    // LE: 0 public, 1 random
    uint8_t ownType = 0;     // LE: the stack's own address type for this connection
    uint64_t ownAddress = 0; // LE: the stack's own address for this connection
    uint32_t hostLink = 0;   // the host's connection, 0 until it answers
    bool mirrored = false;   // BR/EDR: the host's own connection to the device, shown to Android
    Bytes reassembly;        // an L2CAP frame the stack sent in pieces
    std::map<uint16_t, Channel> channels;  // by the local CID
    uint16_t nextCid = 0x0040;

    // LE: the device's GATT database, and ATT.
    std::vector<Attribute> attributes;
    uint16_t attMtu = 23;
    bool attBusy = false;         // a request waits for the host
    std::deque<Bytes> attQueue;   // requests that came while one waited
    std::map<uint16_t, Bytes> readCache;  // the last whole value read, for Read Blob
    std::vector<std::pair<uint16_t, Bytes>> prepared;  // queued long writes
    std::deque<Bytes> indications;
    bool indicationOut = false;
    Smp smp;

    // BR/EDR: the device's RFCOMM services, the authentication under way, and RFCOMM.
    std::vector<Service> services;
    bool authenticating = false;
    uint16_t rfcommCid = 0;  // the local CID of the RFCOMM multiplexer's channel
    bool rfcommOpen = false;
    std::map<uint8_t, Dlc> dlcs;
};

// What a request to the host was for, until it is answered.
struct Pending {
    enum class Kind { ClassicConnect, LeConnect, Gatt, Rfcomm, Pair, Name };
    Kind kind;
    uint16_t handle = 0;   // the connection it is for, if any
    uint64_t address = 0;
    uint8_t tag = 0;       // Gatt: the ATT request's opcode; Rfcomm: the DLCI; Pair: 1 for LE
    uint16_t attHandle = 0;
    uint16_t offset = 0;
    int64_t sentMs = 0;
};

class Controller {
   public:
    // How long the host has to answer before the request fails in Android.
    static constexpr int64_t kHostTimeoutMs = 30000;
    // How long the controller waits for the host's adapter before it starts without it.
    static constexpr int64_t kAdapterWaitMs = 3000;
    // How often an LE connection with nothing to connect to is tried again.
    static constexpr int64_t kInitiateRetryMs = 5000;
    static constexpr uint16_t kAclBufferLength = 1021;
    static constexpr uint16_t kLeBufferLength = 251;
    static constexpr uint8_t kBuffers = 16;

    Controller();

    // The stack opened the HAL: the host is told Android's stack runs.
    void open(int64_t nowMs);
    // The stack closed the HAL: every connection and scan ends, and the host is told.
    void close();
    // Whether the host's adapter is known, or the controller stopped waiting for it.
    bool ready(int64_t nowMs) const;

    // An HCI command and an ACL packet from the stack.
    void command(const Bytes& packet, int64_t nowMs);
    void acl(const Bytes& packet, int64_t nowMs);
    // A control message from the host. Messages that are not Bluetooth's are ignored.
    void hostMessage(const v1::Envelope& envelope, int64_t nowMs);
    // Time passes: discovery ends, requests the host never answered fail.
    void tick(int64_t nowMs);
    // What is to be sent, in order.
    std::vector<Outgoing> take();

    // For the tests and the logs.
    size_t linkCount() const { return mLinks.size(); }
    uint64_t address() const { return mAddress; }
    bool leScanning() const { return mLeScan; }

   private:
    // HCI out.
    void event(uint8_t code, const Bytes& params);
    void complete(uint16_t opcode, const Bytes& params);
    void status(uint8_t status, uint16_t opcode);
    void leMeta(uint8_t subevent, const Bytes& params);
    void sendAcl(Link& link, const Bytes& pdu);
    void sendL2cap(Link& link, uint16_t cid, const Bytes& payload);
    // Control messages out.
    void toHost(const v1::Envelope& envelope);
    uint32_t request(Pending pending, int64_t nowMs);
    void sendUse();
    void sendScan();

    // Commands.
    void connectionCommand(uint16_t opcode, Reader& in, int64_t nowMs);
    void leCommand(uint16_t opcode, Reader& in, int64_t nowMs);
    void securityCommand(uint16_t opcode, Reader& in, int64_t nowMs);
    void handleCommand(uint16_t opcode, Reader& in);
    Link* link(uint16_t handle);
    Link* linkTo(uint64_t address, bool le);
    Link& addLink(uint64_t address, bool le);
    void dropLink(uint16_t handle, uint8_t reason, bool tell);
    void connectionComplete(uint8_t status, uint64_t address, uint16_t handle);
    void leConnectionComplete(uint8_t status, Link* link, uint64_t address, uint8_t type);
    void initiate(int64_t nowMs);
    void endInquiry(bool tell);
    void mirrorHostConnections();
    std::string nameOf(uint64_t address) const;
    uint32_t classOf(uint64_t address) const;

    // Host messages.
    void adapter(const v1::HostBluetoothAdapter& adapter);
    void connected(const v1::BluetoothConnected& connected);
    void advertisement(const v1::BluetoothAdvertisement& advertisement, int64_t nowMs);
    void found(const v1::BluetoothFound& found);
    void gattResult(const v1::BluetoothGattResult& result);
    void gattValue(const v1::BluetoothGattValue& value);
    void rfcommOpened(const v1::BluetoothRfcommOpened& opened);
    void rfcommData(const v1::BluetoothRfcommData& data);
    void rfcommClosed(uint32_t stream);
    void paired(const v1::BluetoothPaired& paired);
    void name(const v1::BluetoothName& name);
    void linkLost(uint32_t hostLink);

    // The device's side, over a connection (peer.cpp).
    void l2capFrame(Link& link, const Bytes& frame, int64_t nowMs);
    void signalling(Link& link, Reader& in);
    void leSignalling(Link& link, Reader& in);
    void att(Link& link, const Bytes& pdu, int64_t nowMs);
    void attError(Link& link, uint8_t opcode, uint16_t handle, uint8_t code);
    void attRead(Link& link, uint8_t opcode, uint16_t handle, uint16_t offset, int64_t nowMs);
    void attNext(Link& link, int64_t nowMs);
    void attValue(Link& link, uint8_t opcode, uint16_t handle, uint16_t offset, const Bytes& value);
    void sendIndication(Link& link);
    const Attribute* attribute(const Link& link, uint16_t handle) const;
    Bytes declarationValue(const Link& link, const Attribute& attribute) const;
    void smp(Link& link, const Bytes& pdu, int64_t nowMs);
    void smpPaired(Link& link, bool ok);
    void smpEncrypted(Link& link);
    void sdp(Link& link, Channel& channel, const Bytes& pdu);
    void rfcomm(Link& link, Channel& channel, const Bytes& frame, int64_t nowMs);
    void rfcommMux(Link& link, Channel& channel, Reader& in);
    void rfcommSend(Link& link, uint8_t dlci, uint8_t control, bool command, const Bytes& info,
                    std::optional<uint8_t> credits = std::nullopt);
    void rfcommFlush(Link& link, Dlc& dlc);
    void closeDlc(Link& link, uint8_t dlci, bool tellHost);

    std::deque<Outgoing> mOut;

    // The host's adapter.
    bool mAdapterKnown = false;
    bool mRadioOn = false;
    uint64_t mAddress = 0x0200'00D5'A001;
    std::vector<HostDevice> mPaired;
    std::map<uint64_t, std::string> mNames;      // names heard of, by address
    std::map<uint64_t, uint32_t> mClasses;       // classes of device heard of
    int64_t mOpenedMs = 0;
    bool mOpen = false;

    // The stack's settings.
    std::array<uint8_t, 248> mLocalName{};
    uint32_t mClassOfDevice = 0;
    uint8_t mScanEnable = 0;
    uint8_t mInquiryMode = 0;
    uint64_t mRandomAddress = 0;

    // Discovery.
    bool mLeScan = false;
    bool mLeFilterDuplicates = false;
    std::set<std::pair<uint64_t, bool>> mReported;
    bool mInquiry = false;
    int64_t mInquiryEndMs = 0;
    std::set<uint64_t> mInquiryFound;

    // LE connections being made.
    struct Initiating {
        bool active = false;
        bool acceptList = false;
        uint64_t peer = 0;
        uint8_t peerType = 0;
        uint8_t ownType = 0;
        uint16_t interval = 0x18;
        uint16_t latency = 0;
        uint16_t timeout = 0x1F4;
        uint64_t trying = 0;   // the address the host is connecting to now, or 0
        uint8_t tryingType = 0;
        std::set<uint64_t> tried;
        int64_t lastRoundMs = 0;
    } mInitiating;
    std::set<std::pair<uint8_t, uint64_t>> mAcceptList;

    // Connections, by handle; requests waiting for the host, by request number.
    std::map<uint16_t, Link> mLinks;
    uint16_t mNextHandle = 0x0001;
    std::map<uint32_t, Pending> mPending;
    uint32_t mNextRequest = 1;
    std::set<uint64_t> mIncoming;  // BR/EDR connection requests shown and not yet answered
    std::set<uint64_t> mCancelledConnects;
};

}  // namespace dsa::bluetooth
