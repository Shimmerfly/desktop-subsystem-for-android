// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The Bluetooth HAL's rules: its control messages against the checked-in protocol vectors, so
// they stay in step with the Rust and Kotlin sides; what the virtual controller answers
// Android's stack as it starts; and the paths an app's Bluetooth takes through it to a fake
// host: a low energy scan, a GATT read and a notification, an RFCOMM connection's bytes, and a
// pairing. The protocol folder is the only argument.

#include <algorithm>
#include <fstream>
#include <sstream>
#include <string>
#include <vector>

#include "aes.h"
#include "control.pb.h"
#include "controller.h"
#include "hci_opcodes.h"
#include "test_main.h"

using namespace dsa::bluetooth;

namespace {

std::string gProtocolDir;

Bytes vectorBytes(const std::string& name) {
    std::ifstream in(gProtocolDir + "/vectors/control.vectors");
    std::string line;
    while (std::getline(in, line)) {
        std::istringstream fields(line);
        std::string key, hex;
        fields >> key >> hex;
        if (key != name) continue;
        Bytes bytes;
        for (size_t i = 0; hex != "-" && i + 1 < hex.size(); i += 2) {
            bytes.push_back(static_cast<uint8_t>(std::stoi(hex.substr(i, 2), nullptr, 16)));
        }
        return bytes;
    }
    return {};
}

Bytes bytesOf(const v1::Envelope& envelope) {
    const std::string bytes = envelope.SerializeAsString();
    return Bytes(bytes.begin(), bytes.end());
}

constexpr uint64_t kHeadphones = 0x001A7DDA7113ull;
constexpr uint64_t kSensor = 0xC47C8D6A3301ull;
constexpr uint64_t kHostAddress = 0x001122334455ull;

Bytes command(uint16_t opcode, const Bytes& params = {}) {
    Bytes packet;
    put16(packet, opcode);
    put8(packet, static_cast<uint8_t>(params.size()));
    putBytes(packet, params);
    return packet;
}

// What the controller sent, by where it went.
struct Sent {
    std::vector<Bytes> events;
    std::vector<Bytes> acl;
    std::vector<v1::Envelope> host;
};

Sent take(Controller& controller) {
    Sent sent;
    for (Outgoing& out : controller.take()) {
        if (out.kind == Outgoing::Kind::Event) {
            sent.events.push_back(out.bytes);
        } else if (out.kind == Outgoing::Kind::Acl) {
            sent.acl.push_back(out.bytes);
        } else {
            v1::Envelope envelope;
            envelope.ParseFromArray(out.bytes.data(), static_cast<int>(out.bytes.size()));
            sent.host.push_back(envelope);
        }
    }
    return sent;
}

// The return parameters of the Command Complete for `opcode`, or none.
std::optional<Bytes> completed(const Sent& sent, uint16_t opcode) {
    for (const Bytes& event : sent.events) {
        if (event.size() >= 5 && event[0] == 0x0E && (event[3] | (event[4] << 8)) == opcode) {
            return Bytes(event.begin() + 5, event.end());
        }
    }
    return std::nullopt;
}

// The parameters of the first event with `code` (and, for an LE meta event, `subevent`).
std::optional<Bytes> eventOf(const Sent& sent, uint8_t code, int subevent = -1) {
    for (const Bytes& event : sent.events) {
        if (event.size() < 2 || event[0] != code) continue;
        if (subevent >= 0 && (event.size() < 3 || event[2] != subevent)) continue;
        return Bytes(event.begin() + 2, event.end());
    }
    return std::nullopt;
}

const v1::Envelope* hostOf(const Sent& sent, v1::Envelope::BodyCase body) {
    for (const v1::Envelope& envelope : sent.host) {
        if (envelope.body_case() == body) return &envelope;
    }
    return nullptr;
}

// An L2CAP frame to the controller in one ACL packet.
Bytes aclFrame(uint16_t handle, uint16_t cid, const Bytes& payload) {
    Bytes packet;
    put16(packet, static_cast<uint16_t>(handle | (0x2 << 12)));
    put16(packet, static_cast<uint16_t>(payload.size() + 4));
    put16(packet, static_cast<uint16_t>(payload.size()));
    put16(packet, cid);
    putBytes(packet, payload);
    return packet;
}

// The L2CAP payloads the controller sent the stack on `cid`.
std::vector<Bytes> l2capOn(const Sent& sent, uint16_t cid) {
    std::vector<Bytes> out;
    for (const Bytes& packet : sent.acl) {
        if (packet.size() < 8 || (packet[6] | (packet[7] << 8)) != cid) continue;
        out.push_back(Bytes(packet.begin() + 8, packet.end()));
    }
    return out;
}

// A UUID on the Bluetooth base as messages carry it: 16 octets in printed order.
std::string uuidMessage(uint16_t value) {
    std::string uuid = {0, 0, static_cast<char>(value >> 8), static_cast<char>(value & 0xFF),
                        0, 0, 0x10, 0, static_cast<char>(0x80), 0, 0, static_cast<char>(0x80),
                        0x5F, static_cast<char>(0x9B), 0x34, static_cast<char>(0xFB)};
    return uuid;
}

v1::Envelope adapterOn() {
    v1::Envelope envelope;
    auto* adapter = envelope.mutable_host_bluetooth_adapter();
    adapter->set_radio(v1::BLUETOOTH_RADIO_ON);
    adapter->set_address(kHostAddress);
    adapter->set_name("DESK");
    auto* headphones = adapter->add_paired();
    headphones->set_address(kHeadphones);
    headphones->set_name("Headphones");
    headphones->set_class_of_device(0x240418);
    headphones->set_paired(true);
    headphones->set_classic(true);
    return envelope;
}

// A controller whose stack started and whose host's radio is on.
Controller started() {
    Controller controller;
    controller.open(0);
    controller.hostMessage(adapterOn(), 0);
    controller.take();
    return controller;
}

// An LE connection to the fake sensor, with its battery service.
uint16_t connectSensor(Controller& controller) {
    Bytes params;
    put16(params, 0x60);
    put16(params, 0x30);
    put8(params, 0);  // no accept list: the peer named
    put8(params, 1);  // random address
    putAddress(params, kSensor);
    put8(params, 0);  // own public address
    put16(params, 0x18);
    put16(params, 0x28);
    put16(params, 0);
    put16(params, 0x1F4);
    put16(params, 0);
    put16(params, 0);
    controller.command(command(op::LE_CREATE_CONNECTION, params), 0);
    Sent sent = take(controller);
    const v1::Envelope* connect = hostOf(sent, v1::Envelope::kBluetoothConnect);
    EXPECT_TRUE(connect != nullptr);
    if (connect == nullptr) return 0;
    EXPECT_EQ(connect->bluetooth_connect().address(), kSensor);
    EXPECT_EQ(connect->bluetooth_connect().transport(), v1::BLUETOOTH_TRANSPORT_LE);

    v1::Envelope answer;
    auto* connected = answer.mutable_bluetooth_connected();
    connected->set_request_id(connect->bluetooth_connect().request_id());
    connected->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
    connected->set_link(7);
    auto add = [&](uint32_t handle, v1::BluetoothGattKind kind, uint16_t uuid) {
        auto* attribute = connected->add_attributes();
        attribute->set_handle(handle);
        attribute->set_kind(kind);
        attribute->set_uuid(uuidMessage(uuid));
        return attribute;
    };
    add(1, v1::BLUETOOTH_GATT_KIND_PRIMARY_SERVICE, 0x180F)->set_end_handle(5);
    auto* level = add(2, v1::BLUETOOTH_GATT_KIND_CHARACTERISTIC, 0x2A19);
    level->set_properties(0x12);
    level->set_value_handle(3);
    add(4, v1::BLUETOOTH_GATT_KIND_DESCRIPTOR, 0x2902);
    add(5, v1::BLUETOOTH_GATT_KIND_DESCRIPTOR, 0x2904);
    controller.hostMessage(answer, 0);
    sent = take(controller);
    const auto complete = eventOf(sent, 0x3E, 0x01);
    EXPECT_TRUE(complete.has_value());
    if (!complete) return 0;
    EXPECT_EQ((*complete)[1], 0x00);  // success
    return static_cast<uint16_t>((*complete)[2] | ((*complete)[3] << 8));
}

}  // namespace

TEST(fr26_bluetooth_use_encodes_as_the_protocol_vector) {
    v1::Envelope envelope;
    envelope.mutable_bluetooth_use()->set_hal(true);
    EXPECT_EQ(bytesOf(envelope), vectorBytes("bluetooth_use_hal"));
    const Bytes bytes = vectorBytes("bluetooth_gatt_value");
    v1::Envelope value;
    EXPECT_TRUE(value.ParseFromString(std::string(bytes.begin(), bytes.end())));
    EXPECT_EQ(value.bluetooth_gatt_value().handle(), 3u);
    EXPECT_EQ(value.bluetooth_gatt_value().value(), std::string("\x57", 1));
}

TEST(fr26_bluetooth_the_host_hears_when_the_stack_starts_and_stops) {
    Controller controller;
    controller.open(0);
    Sent sent = take(controller);
    const v1::Envelope* use = hostOf(sent, v1::Envelope::kBluetoothUse);
    EXPECT_TRUE(use != nullptr && use->bluetooth_use().hal());
    // Not ready until the host's adapter is known, or a short while has passed.
    EXPECT_TRUE(!controller.ready(100));
    EXPECT_TRUE(controller.ready(Controller::kAdapterWaitMs));
    controller.hostMessage(adapterOn(), 10);
    EXPECT_TRUE(controller.ready(10));
    controller.close();
    sent = take(controller);
    use = hostOf(sent, v1::Envelope::kBluetoothUse);
    EXPECT_TRUE(use != nullptr && !use->bluetooth_use().hal());
}

TEST(fr26_bluetooth_controller_answers_what_the_stack_asks_as_it_starts) {
    Controller controller = started();
    for (uint16_t opcode : {op::RESET, op::SET_EVENT_MASK, op::WRITE_LE_HOST_SUPPORT, op::READ_LOCAL_NAME,
                            op::READ_LOCAL_VERSION_INFORMATION, op::READ_LOCAL_SUPPORTED_COMMANDS,
                            op::LE_READ_LOCAL_SUPPORTED_FEATURES, op::LE_READ_SUPPORTED_STATES,
                            op::READ_BUFFER_SIZE, op::LE_READ_BUFFER_SIZE_V1,
                            op::LE_READ_FILTER_ACCEPT_LIST_SIZE, op::WRITE_SIMPLE_PAIRING_MODE,
                            op::LE_GET_VENDOR_CAPABILITIES, op::READ_BD_ADDR}) {
        Bytes params;
        if (opcode == op::SET_EVENT_MASK) params.assign(8, 0xFF);
        if (opcode == op::WRITE_LE_HOST_SUPPORT) params = {1, 0};
        if (opcode == op::WRITE_SIMPLE_PAIRING_MODE) params = {1};
        controller.command(command(opcode, params), 0);
    }
    controller.command(command(op::READ_LOCAL_EXTENDED_FEATURES, {0}), 0);
    controller.command(command(op::READ_LOCAL_EXTENDED_FEATURES, {1}), 0);
    const Sent sent = take(controller);
    EXPECT_EQ(completed(sent, op::RESET), Bytes{0x00});
    EXPECT_EQ(completed(sent, op::READ_LOCAL_NAME).value_or(Bytes()).size(), 249u);
    EXPECT_EQ(completed(sent, op::READ_LOCAL_VERSION_INFORMATION).value_or(Bytes()).size(), 9u);
    const Bytes commands = completed(sent, op::READ_LOCAL_SUPPORTED_COMMANDS).value_or(Bytes());
    EXPECT_EQ(commands.size(), 65u);
    // Reset is octet 5, bit 7; LE Rand octet 27, bit 7.
    EXPECT_TRUE(commands.size() == 65 && (commands[1 + 5] & 0x80) != 0);
    EXPECT_TRUE(commands.size() == 65 && (commands[1 + 27] & 0x80) != 0);
    // No SCO, no role switch, no sniff: the features say so.
    const Bytes features = completed(sent, op::READ_LOCAL_EXTENDED_FEATURES).value_or(Bytes());
    EXPECT_EQ(features.size(), 11u);
    EXPECT_EQ(completed(sent, op::READ_BUFFER_SIZE).value_or(Bytes()).size(), 8u);
    EXPECT_EQ(completed(sent, op::LE_READ_BUFFER_SIZE_V1).value_or(Bytes()).size(), 4u);
    // Android's vendor capabilities are an unknown command, which the stack takes as none.
    EXPECT_EQ(completed(sent, op::LE_GET_VENDOR_CAPABILITIES), Bytes{0x01});
    // The address is the host adapter's.
    Bytes address{0x00};
    putAddress(address, kHostAddress);
    EXPECT_EQ(completed(sent, op::READ_BD_ADDR), address);
}

TEST(fr26_bluetooth_advertisements_the_host_hears_reach_the_stack_while_it_scans) {
    Controller controller = started();
    controller.command(command(op::LE_SET_SCAN_ENABLE, {1, 0}), 0);
    Sent sent = take(controller);
    const v1::Envelope* scan = hostOf(sent, v1::Envelope::kBluetoothScan);
    EXPECT_TRUE(scan != nullptr && scan->bluetooth_scan().le());

    v1::Envelope heard;
    auto* advertisement = heard.mutable_bluetooth_advertisement();
    advertisement->set_address(kSensor);
    advertisement->set_address_type(v1::BLUETOOTH_ADDRESS_TYPE_RANDOM);
    advertisement->set_rssi(-60);
    advertisement->set_data(std::string("\x02\x01\x06\x03\x03\x0f\x18", 7));
    advertisement->set_connectable(true);
    controller.hostMessage(heard, 0);
    sent = take(controller);
    const auto report = eventOf(sent, 0x3E, 0x02);
    EXPECT_TRUE(report.has_value());
    if (report) {
        Bytes expected{0x02, 1, 0x00, 0x01};
        putAddress(expected, kSensor);
        expected.push_back(7);
        putBytes(expected, Bytes{0x02, 0x01, 0x06, 0x03, 0x03, 0x0f, 0x18});
        expected.push_back(static_cast<uint8_t>(-60));
        EXPECT_EQ(*report, expected);
    }
    controller.command(command(op::LE_SET_SCAN_ENABLE, {0, 0}), 0);
    controller.take();
    controller.hostMessage(heard, 0);
    EXPECT_TRUE(!eventOf(take(controller), 0x3E, 0x02).has_value());
}

TEST(fr26_bluetooth_gatt_reads_writes_and_notifications_go_through_the_host) {
    Controller controller = started();
    const uint16_t handle = connectSensor(controller);
    EXPECT_TRUE(handle != 0);

    // The stack discovers the primary services: the device's side answers from the database.
    Bytes discover{0x10, 0x01, 0x00, 0xFF, 0xFF, 0x00, 0x28};
    controller.acl(aclFrame(handle, 0x0004, discover), 0);
    Sent sent = take(controller);
    auto att = l2capOn(sent, 0x0004);
    EXPECT_EQ(att.size(), 1u);
    if (!att.empty()) EXPECT_EQ(att[0], (Bytes{0x11, 6, 0x01, 0x00, 0x05, 0x00, 0x0F, 0x18}));
    // The buffer is handed back.
    EXPECT_TRUE(eventOf(sent, 0x13).has_value());

    // The characteristics.
    controller.acl(aclFrame(handle, 0x0004, {0x08, 0x01, 0x00, 0x05, 0x00, 0x03, 0x28}), 0);
    att = l2capOn(take(controller), 0x0004);
    EXPECT_EQ(att.size(), 1u);
    if (!att.empty()) EXPECT_EQ(att[0], (Bytes{0x09, 7, 0x02, 0x00, 0x12, 0x03, 0x00, 0x19, 0x2A}));

    // The battery level: read on the host.
    controller.acl(aclFrame(handle, 0x0004, {0x0A, 0x03, 0x00}), 0);
    sent = take(controller);
    const v1::Envelope* read = hostOf(sent, v1::Envelope::kBluetoothGattRead);
    EXPECT_TRUE(read != nullptr);
    if (read) {
        EXPECT_EQ(read->bluetooth_gatt_read().link(), 7u);
        EXPECT_EQ(read->bluetooth_gatt_read().handle(), 3u);
        v1::Envelope result;
        result.mutable_bluetooth_gatt_result()->set_request_id(read->bluetooth_gatt_read().request_id());
        result.mutable_bluetooth_gatt_result()->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
        result.mutable_bluetooth_gatt_result()->set_value(std::string("\x57", 1));
        controller.hostMessage(result, 0);
        att = l2capOn(take(controller), 0x0004);
        EXPECT_EQ(att.size(), 1u);
        if (!att.empty()) EXPECT_EQ(att[0], (Bytes{0x0B, 0x57}));
    }

    // Notifications on: a write of the configuration descriptor goes to the host.
    controller.acl(aclFrame(handle, 0x0004, {0x12, 0x04, 0x00, 0x01, 0x00}), 0);
    sent = take(controller);
    const v1::Envelope* write = hostOf(sent, v1::Envelope::kBluetoothGattWrite);
    EXPECT_TRUE(write != nullptr);
    if (write) {
        EXPECT_EQ(write->bluetooth_gatt_write().handle(), 4u);
        EXPECT_EQ(write->bluetooth_gatt_write().value(), std::string("\x01\x00", 2));
        EXPECT_TRUE(write->bluetooth_gatt_write().with_response());
        v1::Envelope result;
        result.mutable_bluetooth_gatt_result()->set_request_id(write->bluetooth_gatt_write().request_id());
        result.mutable_bluetooth_gatt_result()->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
        controller.hostMessage(result, 0);
        att = l2capOn(take(controller), 0x0004);
        EXPECT_EQ(att.size(), 1u);
        if (!att.empty()) EXPECT_EQ(att[0], Bytes{0x13});
    }

    // A value the device notifies.
    v1::Envelope value;
    value.mutable_bluetooth_gatt_value()->set_link(7);
    value.mutable_bluetooth_gatt_value()->set_handle(3);
    value.mutable_bluetooth_gatt_value()->set_value(std::string("\x56", 1));
    controller.hostMessage(value, 0);
    att = l2capOn(take(controller), 0x0004);
    EXPECT_EQ(att.size(), 1u);
    if (!att.empty()) EXPECT_EQ(att[0], (Bytes{0x1B, 0x03, 0x00, 0x56}));

    // A refusal from the device comes back as its ATT error.
    controller.acl(aclFrame(handle, 0x0004, {0x0A, 0x05, 0x00}), 0);
    sent = take(controller);
    read = hostOf(sent, v1::Envelope::kBluetoothGattRead);
    EXPECT_TRUE(read != nullptr);
    if (read) {
        v1::Envelope result;
        result.mutable_bluetooth_gatt_result()->set_request_id(read->bluetooth_gatt_read().request_id());
        result.mutable_bluetooth_gatt_result()->set_outcome(v1::BLUETOOTH_OUTCOME_REFUSED);
        result.mutable_bluetooth_gatt_result()->set_att_error(0x02);
        controller.hostMessage(result, 0);
        att = l2capOn(take(controller), 0x0004);
        EXPECT_EQ(att.size(), 1u);
        if (!att.empty()) EXPECT_EQ(att[0], (Bytes{0x01, 0x0A, 0x05, 0x00, 0x02}));
    }

    // The host lost the device: the stack hears it disconnected.
    v1::Envelope lost;
    lost.mutable_bluetooth_link_lost()->set_link(7);
    controller.hostMessage(lost, 0);
    EXPECT_TRUE(eventOf(take(controller), 0x05).has_value());
    EXPECT_EQ(controller.linkCount(), 0u);
}

TEST(fr26_bluetooth_rfcomm_bytes_pass_through_in_order) {
    Controller controller = started();
    Bytes params;
    putAddress(params, kHeadphones);
    putBytes(params, Bytes{0x18, 0xCC, 0x01, 0x00, 0x00, 0x00, 0x01});
    controller.command(command(op::CREATE_CONNECTION, params), 0);
    Sent sent = take(controller);
    const v1::Envelope* connect = hostOf(sent, v1::Envelope::kBluetoothConnect);
    EXPECT_TRUE(connect != nullptr);
    if (!connect) return;
    v1::Envelope answer;
    auto* connected = answer.mutable_bluetooth_connected();
    connected->set_request_id(connect->bluetooth_connect().request_id());
    connected->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
    connected->set_link(9);
    auto* service = connected->add_services();
    service->set_uuid(uuidMessage(0x1101));
    service->set_name("Serial");
    service->set_channel(3);
    controller.hostMessage(answer, 0);
    sent = take(controller);
    const auto complete = eventOf(sent, 0x03);
    EXPECT_TRUE(complete.has_value());
    if (!complete) return;
    EXPECT_EQ((*complete)[0], 0x00);
    const uint16_t handle = static_cast<uint16_t>((*complete)[1] | ((*complete)[2] << 8));

    // The stack opens RFCOMM's L2CAP channel.
    controller.acl(aclFrame(handle, 0x0001, {0x02, 0x01, 0x04, 0x00, 0x03, 0x00, 0x40, 0x00}), 0);
    auto signalling = l2capOn(take(controller), 0x0001);
    EXPECT_TRUE(signalling.size() >= 1);
    if (signalling.empty()) return;
    EXPECT_EQ(signalling[0][0], 0x03);
    const uint16_t local = static_cast<uint16_t>(signalling[0][4] | (signalling[0][5] << 8));
    EXPECT_EQ((signalling[0][8] | (signalling[0][9] << 8)), 0);  // success

    // The multiplexer, then channel 3 (DLCI 6), which opens a connection on the host.
    controller.acl(aclFrame(handle, local, {0x03, 0x3F, 0x01, 0x1C}), 0);
    auto rfcomm = l2capOn(take(controller), 0x0040);
    EXPECT_TRUE(!rfcomm.empty() && rfcomm[0][1] == 0x73);  // UA
    controller.acl(aclFrame(handle, local, {0x03, 0xEF, 0x15, 0x83, 0x11, 0x06, 0xF0, 0x00, 0x00, 0x7F, 0x00,
                                            0x00, 0x07, 0x70}),
                   0);
    rfcomm = l2capOn(take(controller), 0x0040);
    EXPECT_TRUE(!rfcomm.empty() && rfcomm[0][3] == 0x81);  // the PN answer
    controller.acl(aclFrame(handle, local, {0x1B, 0x3F, 0x01, 0x00}), 0);
    sent = take(controller);
    const v1::Envelope* open = hostOf(sent, v1::Envelope::kBluetoothRfcommOpen);
    EXPECT_TRUE(open != nullptr);
    if (!open) return;
    EXPECT_EQ(open->bluetooth_rfcomm_open().link(), 9u);
    EXPECT_EQ(open->bluetooth_rfcomm_open().channel(), 3u);
    v1::Envelope opened;
    opened.mutable_bluetooth_rfcomm_opened()->set_request_id(open->bluetooth_rfcomm_open().request_id());
    opened.mutable_bluetooth_rfcomm_opened()->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
    opened.mutable_bluetooth_rfcomm_opened()->set_stream(5);
    controller.hostMessage(opened, 0);
    rfcomm = l2capOn(take(controller), 0x0040);
    EXPECT_TRUE(!rfcomm.empty() && rfcomm[0][0] == 0x1B && rfcomm[0][1] == 0x73);  // UA on DLCI 6

    // Bytes from the app, with credits, reach the host's connection unchanged.
    controller.acl(aclFrame(handle, local, {0x1B, 0xFF, 0x05, 0x05, 'A', 'T', 0x00}), 0);
    sent = take(controller);
    const v1::Envelope* data = hostOf(sent, v1::Envelope::kBluetoothRfcommData);
    EXPECT_TRUE(data != nullptr);
    if (data) {
        EXPECT_EQ(data->bluetooth_rfcomm_data().stream(), 5u);
        EXPECT_EQ(data->bluetooth_rfcomm_data().data(), "AT");
    }
    // And the device's answer reaches the app.
    v1::Envelope reply;
    reply.mutable_bluetooth_rfcomm_data()->set_stream(5);
    reply.mutable_bluetooth_rfcomm_data()->set_data("OK");
    controller.hostMessage(reply, 0);
    rfcomm = l2capOn(take(controller), 0x0040);
    EXPECT_EQ(rfcomm.size(), 1u);
    if (!rfcomm.empty()) {
        const Bytes& frame = rfcomm[0];
        EXPECT_EQ(frame[0], 0x19);  // DLCI 6, from the responder
        EXPECT_EQ(frame[1], 0xEF);
        EXPECT_EQ(Bytes(frame.begin() + 3, frame.end() - 1), (Bytes{'O', 'K'}));
    }
}

TEST(fr26_bluetooth_pairing_asks_the_host_first) {
    Controller controller = started();
    Bytes params;
    putAddress(params, kHeadphones);
    putBytes(params, Bytes{0x18, 0xCC, 0x01, 0x00, 0x00, 0x00, 0x01});
    controller.command(command(op::CREATE_CONNECTION, params), 0);
    const v1::Envelope* connect = hostOf(take(controller), v1::Envelope::kBluetoothConnect);
    Sent sent;
    if (connect) {
        v1::Envelope answer;
        answer.mutable_bluetooth_connected()->set_request_id(connect->bluetooth_connect().request_id());
        answer.mutable_bluetooth_connected()->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
        answer.mutable_bluetooth_connected()->set_link(9);
        controller.hostMessage(answer, 0);
    }
    sent = take(controller);
    const auto complete = eventOf(sent, 0x03);
    EXPECT_TRUE(complete.has_value());
    if (!complete) return;
    const Bytes handle{(*complete)[1], (*complete)[2]};

    controller.command(command(op::AUTHENTICATION_REQUESTED, handle), 0);
    EXPECT_TRUE(eventOf(take(controller), 0x17).has_value());  // link key request
    Bytes address;
    putAddress(address, kHeadphones);
    controller.command(command(op::LINK_KEY_REQUEST_NEGATIVE_REPLY, address), 0);
    sent = take(controller);
    const v1::Envelope* pair = hostOf(sent, v1::Envelope::kBluetoothPair);
    EXPECT_TRUE(pair != nullptr);
    if (!pair) return;
    EXPECT_EQ(pair->bluetooth_pair().address(), kHeadphones);
    EXPECT_EQ(pair->bluetooth_pair().transport(), v1::BLUETOOTH_TRANSPORT_CLASSIC);
    // Nothing goes on in Android until the host has paired.
    EXPECT_TRUE(!eventOf(sent, 0x31).has_value());
    v1::Envelope paired;
    paired.mutable_bluetooth_paired()->set_request_id(pair->bluetooth_pair().request_id());
    paired.mutable_bluetooth_paired()->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
    controller.hostMessage(paired, 0);
    EXPECT_TRUE(eventOf(take(controller), 0x31).has_value());  // IO capability request
    Bytes io = address;
    putBytes(io, Bytes{0x01, 0x00, 0x03});
    controller.command(command(op::IO_CAPABILITY_REQUEST_REPLY, io), 0);
    sent = take(controller);
    EXPECT_TRUE(eventOf(sent, 0x32).has_value());
    EXPECT_TRUE(eventOf(sent, 0x33).has_value());  // user confirmation, which the agent gives
    controller.command(command(op::USER_CONFIRMATION_REQUEST_REPLY, address), 0);
    sent = take(controller);
    EXPECT_TRUE(eventOf(sent, 0x18).has_value());  // a link key for the stack to keep
    const auto done = eventOf(sent, 0x06);
    EXPECT_TRUE(done.has_value() && (*done)[0] == 0x00);
}

TEST(fr26_bluetooth_off_on_the_host_fails_connections_and_drops_links) {
    Controller controller = started();
    const uint16_t handle = connectSensor(controller);
    EXPECT_TRUE(handle != 0);
    v1::Envelope off;
    off.mutable_host_bluetooth_adapter()->set_radio(v1::BLUETOOTH_RADIO_OFF);
    controller.hostMessage(off, 0);
    EXPECT_TRUE(eventOf(take(controller), 0x05).has_value());
    EXPECT_EQ(controller.linkCount(), 0u);
    Bytes params;
    putAddress(params, kHeadphones);
    putBytes(params, Bytes{0x18, 0xCC, 0x01, 0x00, 0x00, 0x00, 0x01});
    controller.command(command(op::CREATE_CONNECTION, params), 0);
    const Sent sent = take(controller);
    const auto complete = eventOf(sent, 0x03);
    EXPECT_TRUE(complete.has_value() && (*complete)[0] == 0x04);  // page timeout
    EXPECT_TRUE(hostOf(sent, v1::Envelope::kBluetoothConnect) == nullptr);
}

TEST(fr26_bluetooth_requests_the_host_never_answers_fail_in_time) {
    Controller controller = started();
    Bytes params;
    putAddress(params, kHeadphones);
    putBytes(params, Bytes{0x18, 0xCC, 0x01, 0x00, 0x00, 0x00, 0x01});
    controller.command(command(op::CREATE_CONNECTION, params), 0);
    controller.take();
    controller.tick(Controller::kHostTimeoutMs + 1);
    const auto complete = eventOf(take(controller), 0x03);
    EXPECT_TRUE(complete.has_value() && (*complete)[0] == 0x04);
}

TEST(nfr5_bluetooth_bad_packets_from_the_stack_are_dropped) {
    Controller controller = started();
    controller.command({0x03}, 0);
    controller.command({0x03, 0x0C, 0x05, 0x01}, 0);
    controller.acl({0x01}, 0);
    controller.acl(aclFrame(0x0EEE, 0x0004, {0x0A}), 0);
    const uint16_t handle = connectSensor(controller);
    controller.acl(aclFrame(handle, 0x0004, {}), 0);
    controller.acl(aclFrame(handle, 0x0004, {0x0A}), 0);
    controller.acl(aclFrame(handle, 0x0006, {0x03, 0x01}), 0);
    controller.acl(aclFrame(handle, 0x0005, {0x12, 0x01, 0xFF, 0xFF}), 0);
    take(controller);
    EXPECT_EQ(controller.linkCount(), 1u);
}

TEST(fr26_bluetooth_aes_and_c1_match_the_specifications) {
    // FIPS-197, appendix C.1.
    const Block key = {0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f};
    const Block plain = {0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff};
    const Block cipher = {0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4, 0xc5, 0x5a};
    EXPECT_EQ(aes128(key, plain), cipher);
    // The Core specification's example of c1 (Vol 3, Part H, 2.2.3).
    Block r = {0x57, 0x83, 0xD5, 0x21, 0x56, 0xAD, 0x6F, 0x0E, 0x63, 0x88, 0x27, 0x4E, 0xC6, 0x70, 0x2E, 0xE0};
    std::reverse(r.begin(), r.end());
    const std::array<uint8_t, 7> preq = {0x01, 0x01, 0x00, 0x00, 0x10, 0x07, 0x07};
    const std::array<uint8_t, 7> pres = {0x02, 0x03, 0x00, 0x00, 0x08, 0x00, 0x05};
    Block expected = {0x1e, 0x1e, 0x3f, 0xef, 0x87, 0x89, 0x88, 0xea, 0xd2, 0xa7, 0x4d, 0xc5, 0xbe, 0xf1, 0x3b, 0x86};
    std::reverse(expected.begin(), expected.end());
    EXPECT_EQ(smpC1(Block{}, r, preq, pres, 0x01, 0xA1A2A3A4A5A6ull, 0x00, 0xB1B2B3B4B5B6ull), expected);
}

namespace {

constexpr uint64_t kWatch = 0xD244197A0C5Eull;
constexpr uint64_t kPhone = 0x5A1022334455ull;

// A controller whose stack started and whose host can advertise and serve GATT.
Controller startedAsPeripheral() {
    Controller controller;
    controller.open(0);
    v1::Envelope adapter = adapterOn();
    adapter.mutable_host_bluetooth_adapter()->set_peripheral(true);
    controller.hostMessage(adapter, 0);
    controller.take();
    return controller;
}

uint16_t handleOf(const Bytes& leConnectionComplete) {
    return static_cast<uint16_t>(leConnectionComplete[2] | (leConnectionComplete[3] << 8));
}

// The ATT request the controller last made of the stack's GATT server.
Bytes lastAtt(const Sent& sent) {
    const auto att = l2capOn(sent, 0x0004);
    return att.empty() ? Bytes() : att.back();
}

// The stack answers over ATT on `handle`, and what the controller sends next comes back.
Sent stackAnswers(Controller& controller, uint16_t handle, const Bytes& pdu) {
    controller.acl(aclFrame(handle, 0x0004, pdu), 0);
    return take(controller);
}

Bytes multiAdvertising(uint8_t sub, const Bytes& body) {
    Bytes params{sub};
    putBytes(params, body);
    return command(op::LE_MULTI_ADVT, params);
}

// An element of a GATT service as the stack's Bluetooth app hands it over: type, handle,
// properties, permissions (read and write), UUID.
Bytes serviceElement(uint8_t type, uint16_t handle, uint8_t properties, uint16_t uuid) {
    Bytes out{type};
    put16(out, handle);
    put8(out, properties);
    put16(out, 0x0011);
    const std::string printed = uuidMessage(uuid);
    out.insert(out.end(), printed.begin(), printed.end());
    return out;
}

// DSA_GATT_SERVICE's parameters: `what` (1 a part, 2 the last part), then the elements.
Bytes serviceCommand(uint8_t what, const std::vector<Bytes>& elements) {
    Bytes out{what};
    for (const Bytes& element : elements) putBytes(out, element);
    return out;
}

// The heart rate service, as the stack numbered it, whole in one command.
Bytes heartRateService() {
    return serviceCommand(0x02, {serviceElement(0, 40, 0, 0x180D), serviceElement(3, 42, 0x10, 0x2A37),
                                 serviceElement(4, 43, 0, 0x2902), serviceElement(3, 45, 0x02, 0x2A38)});
}

std::vector<uint32_t> servedHandles(const Sent& sent) {
    std::vector<uint32_t> handles;
    const v1::Envelope* serve = hostOf(sent, v1::Envelope::kBluetoothServe);
    if (serve == nullptr) return {0xFFFFFFFF};
    for (const auto& attribute : serve->bluetooth_serve().attributes()) handles.push_back(attribute.handle());
    return handles;
}

}  // namespace

TEST(fr26_bluetooth_a_connection_the_stack_waits_for_waits_on_the_host_not_a_timer) {
    Controller controller = started();
    for (uint64_t address : {kSensor, kWatch}) {
        Bytes entry{1};
        putAddress(entry, address);
        controller.command(command(op::LE_ADD_DEVICE_TO_FILTER_ACCEPT_LIST, entry), 0);
    }
    Bytes params;
    put16(params, 0x60);
    put16(params, 0x30);
    put8(params, 1);  // the accept list
    put8(params, 0);
    putAddress(params, 0);
    put8(params, 0);
    putBytes(params, Bytes(12, 0));
    controller.command(command(op::LE_CREATE_CONNECTION, params), 0);
    Sent sent = take(controller);
    std::vector<v1::BluetoothConnect> asked;
    for (const auto& envelope : sent.host) {
        if (envelope.has_bluetooth_connect()) asked.push_back(envelope.bluetooth_connect());
    }
    // The host waits for both at once, and nothing wakes the controller meanwhile.
    EXPECT_EQ(asked.size(), 2u);
    for (const auto& connect : asked) EXPECT_TRUE(connect.wait());
    EXPECT_EQ(controller.nextDeadline(), -1);
    // The stack holds a connection it waits for: the host hears the stack is busy.
    const v1::Envelope* use = hostOf(sent, v1::Envelope::kBluetoothUse);
    EXPECT_TRUE(use != nullptr && use->bluetooth_use().busy());
    controller.tick(1'000'000);
    EXPECT_TRUE(hostOf(take(controller), v1::Envelope::kBluetoothConnect) == nullptr);

    // The watch comes in reach: it connects, and the host stops waiting for the sensor.
    v1::Envelope answer;
    auto* connected = answer.mutable_bluetooth_connected();
    connected->set_request_id(asked[1].request_id());
    connected->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
    connected->set_link(9);
    controller.hostMessage(answer, 0);
    sent = take(controller);
    EXPECT_TRUE(eventOf(sent, 0x3E, 0x01).has_value());
    const v1::Envelope* cancel = hostOf(sent, v1::Envelope::kBluetoothConnectCancel);
    EXPECT_TRUE(cancel != nullptr &&
                cancel->bluetooth_connect_cancel().request_id() == asked[0].request_id());
}

TEST(fr26_an_app_can_advertise_and_serve_gatt) {
    Controller controller = startedAsPeripheral();
    // The stack learns it has Android's multi-advertising.
    controller.command(command(op::LE_GET_VENDOR_CAPABILITIES), 0);
    const auto capabilities = completed(take(controller), op::LE_GET_VENDOR_CAPABILITIES);
    EXPECT_TRUE(capabilities.has_value() && (*capabilities)[0] == 0x00 &&
                (*capabilities)[1] == Controller::kAdvertisingSets);

    // An app adds the heart rate service. The stack's Bluetooth app hands it to the controller
    // as the stack adds it: the service at 40, the measurement (value 42) with its client
    // configuration at 43, and the body sensor location (value 45).
    controller.command(command(op::DSA_GATT_SERVICE, heartRateService()), 0);
    Sent sent = take(controller);
    EXPECT_TRUE((completed(sent, op::DSA_GATT_SERVICE) == Bytes{0x00}));
    // The host publishes it at once, with the stack's handles, and nothing connects to the
    // stack to learn it.
    const v1::Envelope* serve = hostOf(sent, v1::Envelope::kBluetoothServe);
    EXPECT_TRUE(serve != nullptr);
    if (serve == nullptr) return;
    std::vector<uint32_t> handles;
    for (const auto& attribute : serve->bluetooth_serve().attributes()) handles.push_back(attribute.handle());
    EXPECT_TRUE((handles == std::vector<uint32_t>{40, 41, 43, 44}));
    const auto& service = serve->bluetooth_serve().attributes(0);
    EXPECT_EQ(service.kind(), v1::BLUETOOTH_GATT_KIND_PRIMARY_SERVICE);
    EXPECT_EQ(service.end_handle(), 45u);
    EXPECT_EQ(service.uuid(), uuidMessage(0x180D));
    EXPECT_EQ(serve->bluetooth_serve().attributes(1).value_handle(), 42u);
    EXPECT_EQ(serve->bluetooth_serve().attributes(1).properties(), 0x10u);
    EXPECT_EQ(serve->bluetooth_serve().attributes(2).uuid(), uuidMessage(0x2902));
    EXPECT_TRUE(!eventOf(sent, 0x3E, 0x01).has_value());
    EXPECT_EQ(controller.linkCount(), 0u);

    // It advertises set 1, connectable, with the heart rate service: on the air at once.
    Bytes parameters;
    put16(parameters, 0xA0);
    put16(parameters, 0xA0);
    put8(parameters, 0x00);  // ADV_IND
    putBytes(parameters, Bytes(1 + 6 + 1 + 6 + 1 + 1, 0));
    put8(parameters, 1);  // the set
    put8(parameters, 0);
    controller.command(multiAdvertising(0x01, parameters), 0);
    const Bytes data{2, 0x01, 0x06, 3, 0x03, 0x0D, 0x18};
    Bytes setData{static_cast<uint8_t>(data.size())};
    putBytes(setData, data);
    setData.resize(1 + 31, 0);
    put8(setData, 1);
    controller.command(multiAdvertising(0x02, setData), 0);
    controller.take();
    controller.command(multiAdvertising(0x05, Bytes{1, 1}), 0);
    sent = take(controller);
    EXPECT_TRUE(!eventOf(sent, 0x3E, 0x01).has_value());
    const v1::Envelope* advertise = hostOf(sent, v1::Envelope::kBluetoothAdvertise);
    EXPECT_TRUE(advertise != nullptr);
    if (advertise == nullptr) return;
    EXPECT_TRUE(advertise->bluetooth_advertise().on());
    EXPECT_TRUE(advertise->bluetooth_advertise().connectable());
    EXPECT_EQ(advertise->bluetooth_advertise().set(), 1u);
    EXPECT_EQ(advertise->bluetooth_advertise().data(), std::string(data.begin(), data.end()));
    EXPECT_TRUE(controller.busy());

    // A remote central reads the measurement: the stack is asked over that central's own
    // connection, and its answer goes back.
    v1::Envelope read;
    auto* request = read.mutable_bluetooth_central_request();
    request->set_request_id(5);
    request->set_central(kPhone);
    request->set_kind(v1::BLUETOOTH_CENTRAL_REQUEST_KIND_READ);
    request->set_handle(42);
    request->set_mtu(185);
    controller.hostMessage(read, 0);
    sent = take(controller);
    const auto central = eventOf(sent, 0x3E, 0x01);
    EXPECT_TRUE(central.has_value());
    if (!central) return;
    const uint16_t phone = handleOf(*central);
    EXPECT_EQ((*central)[4], 0x01);
    EXPECT_TRUE((lastAtt(sent) == Bytes{0x02, 185, 0}));
    sent = stackAnswers(controller, phone, Bytes{0x03, 185, 0});
    EXPECT_TRUE((lastAtt(sent) == Bytes{0x0A, 42, 0}));
    sent = stackAnswers(controller, phone, Bytes{0x0B, 0x00, 72});
    const v1::Envelope* answer = hostOf(sent, v1::Envelope::kBluetoothCentralAnswer);
    EXPECT_TRUE(answer != nullptr && answer->bluetooth_central_answer().request_id() == 5u &&
                answer->bluetooth_central_answer().value() == std::string("\x00\x48", 2));

    // It subscribes: the client configuration the stack declared is written.
    v1::Envelope subscribe;
    request = subscribe.mutable_bluetooth_central_request();
    request->set_request_id(6);
    request->set_central(kPhone);
    request->set_kind(v1::BLUETOOTH_CENTRAL_REQUEST_KIND_SUBSCRIBE);
    request->set_handle(42);
    request->set_subscription(1);
    controller.hostMessage(subscribe, 0);
    sent = take(controller);
    EXPECT_TRUE((lastAtt(sent) == Bytes{0x12, 43, 0, 0x01, 0x00}));
    sent = stackAnswers(controller, phone, Bytes{0x13});
    EXPECT_TRUE(hostOf(sent, v1::Envelope::kBluetoothCentralAnswer) != nullptr);

    // The app indicates: the host sends it, and the stack hears it confirmed once it has.
    sent = stackAnswers(controller, phone, Bytes{0x1D, 42, 0, 0x00, 75});
    const v1::Envelope* notify = hostOf(sent, v1::Envelope::kBluetoothServerNotify);
    EXPECT_TRUE(notify != nullptr);
    if (notify == nullptr) return;
    EXPECT_EQ(notify->bluetooth_server_notify().central(), kPhone);
    EXPECT_TRUE(notify->bluetooth_server_notify().indication());
    EXPECT_TRUE(l2capOn(sent, 0x0004).empty());
    v1::Envelope notified;
    notified.mutable_bluetooth_server_notified()->set_request_id(notify->bluetooth_server_notify().request_id());
    notified.mutable_bluetooth_server_notified()->set_outcome(v1::BLUETOOTH_OUTCOME_OK);
    controller.hostMessage(notified, 0);
    EXPECT_TRUE((lastAtt(take(controller)) == Bytes{0x1E}));

    // The central leaves; the app stops advertising.
    v1::Envelope gone;
    gone.mutable_bluetooth_central_gone()->set_central(kPhone);
    controller.hostMessage(gone, 0);
    EXPECT_TRUE(eventOf(take(controller), 0x05).has_value());
    controller.command(multiAdvertising(0x05, Bytes{0, 1}), 0);
    sent = take(controller);
    advertise = hostOf(sent, v1::Envelope::kBluetoothAdvertise);
    EXPECT_TRUE(advertise != nullptr && !advertise->bluetooth_advertise().on());
    EXPECT_TRUE(!controller.busy());
}

TEST(fr26_bluetooth_without_a_host_that_advertises_the_stack_has_no_advertiser) {
    Controller controller = started();
    controller.command(command(op::LE_GET_VENDOR_CAPABILITIES), 0);
    const auto capabilities = completed(take(controller), op::LE_GET_VENDOR_CAPABILITIES);
    EXPECT_TRUE(capabilities.has_value() && (*capabilities)[0] == 0x01);
    controller.command(command(op::LE_SET_ADVERTISING_ENABLE, Bytes{1}), 0);
    const Sent sent = take(controller);
    const auto enabled = completed(sent, op::LE_SET_ADVERTISING_ENABLE);
    EXPECT_TRUE(enabled.has_value() && (*enabled)[0] == 0x0C);
    EXPECT_TRUE(hostOf(sent, v1::Envelope::kBluetoothAdvertise) == nullptr);
}

TEST(fr26_bluetooth_an_apps_connection_priority_reaches_the_host) {
    Controller controller = started();
    const uint16_t handle = connectSensor(controller);
    Bytes params;
    put16(params, handle);
    put16(params, 6);
    put16(params, 12);  // high priority: at most 15 ms
    put16(params, 0);
    put16(params, 500);
    put16(params, 0);
    put16(params, 0);
    controller.command(command(op::LE_CONNECTION_UPDATE, params), 0);
    const Sent sent = take(controller);
    EXPECT_TRUE(eventOf(sent, 0x3E, 0x03).has_value());
    const v1::Envelope* parameters = hostOf(sent, v1::Envelope::kBluetoothLinkParameters);
    EXPECT_TRUE(parameters != nullptr);
    if (parameters == nullptr) return;
    EXPECT_EQ(parameters->bluetooth_link_parameters().link(), 7u);
    EXPECT_EQ(parameters->bluetooth_link_parameters().interval_max(), 12u);
}

int main(int argc, char** argv) {
    if (argc != 2) {
        std::fprintf(stderr, "usage: %s <dsa/protocol folder>\n", argv[0]);
        return 2;
    }
    gProtocolDir = argv[1];
    return ::dsa::test::runAll();
}

TEST(fr26_bluetooth_a_gatt_server_is_published_without_advertising) {
    Controller controller = startedAsPeripheral();
    // A service of thirteen elements comes in two parts; the host hears of it once whole.
    std::vector<Bytes> elements{serviceElement(0, 1, 0, 0x180F)};
    for (uint16_t i = 0; i < 12; ++i) elements.push_back(serviceElement(3, static_cast<uint16_t>(3 + 2 * i), 0x02, 0x2A19));
    controller.command(command(op::DSA_GATT_SERVICE,
                               serviceCommand(0x01, std::vector<Bytes>(elements.begin(), elements.begin() + 11))), 0);
    Sent sent = take(controller);
    EXPECT_TRUE((completed(sent, op::DSA_GATT_SERVICE) == Bytes{0x00}));
    EXPECT_TRUE(hostOf(sent, v1::Envelope::kBluetoothServe) == nullptr);
    controller.command(command(op::DSA_GATT_SERVICE,
                               serviceCommand(0x02, std::vector<Bytes>(elements.begin() + 11, elements.end()))), 0);
    sent = take(controller);
    EXPECT_EQ(servedHandles(sent).size(), 13u);
    // No app advertises: the database is published all the same, and nothing is on the air.
    EXPECT_TRUE(hostOf(sent, v1::Envelope::kBluetoothAdvertise) == nullptr);

    // A second service joins it, in handle order.
    controller.command(command(op::DSA_GATT_SERVICE, heartRateService()), 0);
    std::vector<uint32_t> handles = servedHandles(take(controller));
    EXPECT_EQ(handles.size(), 17u);
    EXPECT_EQ(handles.front(), 1u);
    EXPECT_EQ(handles[13], 40u);

    // The app removes the first: the host keeps the other.
    Bytes removed{0x03};
    put16(removed, 1);
    controller.command(command(op::DSA_GATT_SERVICE, removed), 0);
    EXPECT_TRUE((servedHandles(take(controller)) == std::vector<uint32_t>{40, 41, 43, 44}));

    // A service whose first element is no service is refused, and the database stays.
    controller.command(command(op::DSA_GATT_SERVICE, serviceCommand(0x02, {serviceElement(3, 60, 0x02, 0x2A19)})), 0);
    sent = take(controller);
    EXPECT_TRUE((completed(sent, op::DSA_GATT_SERVICE) == Bytes{0x12}));
    EXPECT_TRUE(hostOf(sent, v1::Envelope::kBluetoothServe) == nullptr);

    // The stack starts anew: its GATT server is empty, and the host takes the database down.
    controller.command(command(op::RESET), 0);
    EXPECT_TRUE(servedHandles(take(controller)).empty());
}

TEST(nfr3_a_served_database_wakes_nothing) {
    Controller controller = startedAsPeripheral();
    controller.command(command(op::DSA_GATT_SERVICE, heartRateService()), 0);
    controller.take();
    // Publishing waits on nothing: no timer runs for it, idle or not.
    EXPECT_EQ(controller.nextDeadline(), -1);
    EXPECT_TRUE(!controller.busy());
}

TEST(fr26_the_hosts_connected_audio_devices_show_as_connected) {
    Controller controller = started();
    // The host connects its headphones (an audio and video device that renders audio).
    v1::Envelope adapter = adapterOn();
    adapter.mutable_host_bluetooth_adapter()->mutable_paired(0)->set_connected(true);
    controller.hostMessage(adapter, 0);
    Sent sent = take(controller);
    const auto listed = eventOf(sent, 0xFF);
    EXPECT_TRUE(listed.has_value());
    if (!listed) return;
    // DSA_HOST_AUDIO, one device: its address as printed, then A2DP.
    EXPECT_TRUE((*listed == Bytes{op::DSA_HOST_AUDIO, 1, 0x00, 0x1A, 0x7D, 0xDA, 0x71, 0x13, 0x01}));
    // Nothing changed: nothing is sent again.
    controller.hostMessage(adapter, 0);
    EXPECT_TRUE(!eventOf(take(controller), 0xFF).has_value());
    // The stack resets its controller: its Bluetooth app hears the list again.
    controller.command(command(op::RESET), 0);
    sent = take(controller);
    EXPECT_TRUE(eventOf(sent, 0xFF).has_value());
    // The host lets them go: the list is empty.
    controller.hostMessage(adapterOn(), 0);
    const auto empty = eventOf(take(controller), 0xFF);
    EXPECT_TRUE(empty.has_value() && (*empty == Bytes{op::DSA_HOST_AUDIO, 0}));
    // A headset says it takes calls too: A2DP and the headset profile.
    adapter = adapterOn();
    auto* headset = adapter.mutable_host_bluetooth_adapter()->mutable_paired(0);
    headset->set_connected(true);
    headset->set_class_of_device(0x240404);
    controller.hostMessage(adapter, 0);
    const auto both = eventOf(take(controller), 0xFF);
    EXPECT_TRUE(both.has_value() && both->size() == 9 && (*both)[8] == 0x03);
}
