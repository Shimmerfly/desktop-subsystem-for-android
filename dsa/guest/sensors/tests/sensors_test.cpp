// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The sensors HAL's rules: its messages against the checked-in protocol vectors, so they
// stay in step with the Rust and Kotlin sides; the Android sensors the host's become; what
// the host is asked for as the framework turns sensors on and off; the events readings
// become; and the writes into the framework's event queue. The protocol folder is the only
// argument.

#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstring>
#include <fstream>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#include "control.pb.h"
#include "event_queue.h"
#include "fake_port_news.h"
#include "host_link.h"
#include "sensor_messages.h"
#include "sensor_table.h"
#include "test_main.h"
#include "wake_lock.h"

using namespace dsa::sensors;

namespace {

std::string gProtocolDir;

std::vector<uint8_t> vector(const std::string& name) {
    std::ifstream in(gProtocolDir + "/vectors/control.vectors");
    std::string line;
    while (std::getline(in, line)) {
        std::istringstream fields(line);
        std::string key, hex;
        fields >> key >> hex;
        if (key != name) {
            continue;
        }
        std::vector<uint8_t> bytes;
        for (size_t i = 0; hex != "-" && i + 1 < hex.size(); i += 2) {
            bytes.push_back(static_cast<uint8_t>(std::stoi(hex.substr(i, 2), nullptr, 16)));
        }
        return bytes;
    }
    ::dsa::test::fail(__FILE__, __LINE__, "the vectors have no case " + name);
    return {};
}

float half() { return std::sqrt(0.5f); }

HostSensor hostSensor(Kind kind, uint32_t minIntervalUs) {
    HostSensor sensor;
    sensor.kind = kind;
    sensor.name = "Host sensor";
    sensor.vendor = "DSA";
    sensor.maxRange = 10;
    sensor.resolution = 0.5f;
    sensor.minIntervalUs = minIntervalUs;
    return sensor;
}

Reading reading(Kind kind, uint64_t timestampUs, std::vector<float> values) {
    Reading r;
    r.kind = kind;
    r.timestampUs = timestampUs;
    r.values = std::move(values);
    return r;
}

// A queue's shared memory, as the framework lays it out: two counters, a ring and a flag word.
struct FakeQueue {
    std::atomic<uint64_t> read{0};
    std::atomic<uint64_t> write{0};
    std::vector<uint8_t> ring;
    std::atomic<uint32_t> flag{0};
    std::vector<uint32_t> wakes;

    explicit FakeQueue(size_t bytes) : ring(bytes, 0) {}

    EventQueue queue(size_t quantum) {
        return EventQueue(&read, &write, ring.data(), ring.size(), quantum, &flag,
                          [this](std::atomic<uint32_t>* word, uint32_t bits) {
                              word->fetch_or(bits);
                              wakes.push_back(bits);
                          });
    }
};

}  // namespace

TEST(fr26_activate_encodes_as_the_protocol_vector) {
    EXPECT_EQ(encodeActivate(Kind::Accelerometer, true, 20000), vector("sensor_activate"));
}

TEST(fr26_the_sensor_list_decodes_from_the_protocol_vector) {
    const std::vector<uint8_t> bytes = vector("sensor_list");
    const HostMessage message = decodeHostFrame(bytes.data(), bytes.size());
    const auto* list = std::get_if<SensorListMessage>(&message);
    EXPECT_TRUE(list != nullptr);
    if (list == nullptr) return;
    EXPECT_EQ(list->sensors.size(), 1u);
    if (list->sensors.empty()) return;
    EXPECT_TRUE(list->sensors[0].kind == Kind::Gyroscope);
    EXPECT_EQ(list->sensors[0].name, std::string("Gyro"));
    EXPECT_EQ(list->sensors[0].maxRange, 2.0f);
    EXPECT_EQ(list->sensors[0].minIntervalUs, 16000u);
}

TEST(fr26_readings_decode_from_the_protocol_vector) {
    const std::vector<uint8_t> bytes = vector("sensor_readings");
    const HostMessage message = decodeHostFrame(bytes.data(), bytes.size());
    const auto* readings = std::get_if<ReadingsMessage>(&message);
    EXPECT_TRUE(readings != nullptr);
    if (readings == nullptr) return;
    EXPECT_EQ(readings->readings.size(), 1u);
    if (readings->readings.empty()) return;
    EXPECT_TRUE(readings->readings[0].kind == Kind::Light);
    EXPECT_EQ(readings->readings[0].timestampUs, 1000u);
    EXPECT_EQ(readings->readings[0].values, (std::vector<float>{2.5f}));
}

TEST(fr26_a_frame_that_is_not_an_envelope_says_nothing) {
    const uint8_t garbage[] = {'n', 'o', 't', ' ', 'a', 'n', ' ', 'e', 'n', 'v'};
    const HostMessage message = decodeHostFrame(garbage, sizeof(garbage));
    EXPECT_TRUE(std::holds_alternative<std::monostate>(message));
}

TEST(fr26_each_host_sensor_becomes_one_android_sensor) {
    const std::vector<SensorDef> list = sensorList({
        hostSensor(Kind::Light, 100000),
        hostSensor(Kind::Accelerometer, 16000),
        hostSensor(Kind::Gyroscope, 16000),
        hostSensor(Kind::RotationVector, 16000),
        // A second accelerometer is not listed twice.
        hostSensor(Kind::Accelerometer, 5000),
    });
    // The orientation sensor brings the legacy orientation with it.
    EXPECT_EQ(list.size(), 5u);
    if (list.size() != 5) return;
    EXPECT_EQ(list[0].handle, 1);
    EXPECT_EQ(list[0].type, kTypeAccelerometer);
    EXPECT_EQ(list[0].typeAsString, std::string("android.sensor.accelerometer"));
    EXPECT_EQ(list[0].flags, kFlagContinuous);
    EXPECT_EQ(list[0].minDelayUs, 16000);
    EXPECT_EQ(list[0].maxDelayUs, kMaxDelayUs);
    EXPECT_EQ(list[0].maxRange, 10.0f);
    EXPECT_EQ(list[1].type, kTypeGyroscope);
    EXPECT_EQ(list[2].type, kTypeRotationVector);
    EXPECT_EQ(list[3].handle, 4);
    EXPECT_EQ(list[3].type, kTypeLight);
    EXPECT_EQ(list[3].flags, kFlagOnChange);
    EXPECT_EQ(list[3].minDelayUs, 100000);
    EXPECT_EQ(list[4].handle, kOrientationHandle);
    EXPECT_EQ(list[4].type, kTypeOrientation);
}

TEST(fr26_a_sensor_the_host_lacks_is_not_listed) {
    EXPECT_TRUE(sensorList({}).empty());
    const std::vector<SensorDef> list = sensorList({hostSensor(Kind::Light, 100000)});
    EXPECT_EQ(list.size(), 1u);
    EXPECT_TRUE(!kindOfHandle(0));
    EXPECT_TRUE(!kindOfHandle(9));
}

TEST(fr26_a_sensor_runs_on_the_host_only_while_the_framework_has_it_on) {
    Activations activations(sensorList({hostSensor(Kind::Accelerometer, 16000)}));
    // The rate alone asks the host for nothing.
    EXPECT_TRUE(!activations.batch(1, 20'000'000));
    EXPECT_TRUE(!activations.enabled(1));
    EXPECT_TRUE(activations.activate(1, true) == (Request{Kind::Accelerometer, true, 20000}));
    EXPECT_TRUE(activations.enabled(1));
    // Faster than the sensor goes is as fast as it goes.
    EXPECT_TRUE(activations.batch(1, 1'000'000) == (Request{Kind::Accelerometer, true, 16000}));
    EXPECT_EQ(activations.active().size(), 1u);
    EXPECT_TRUE(activations.activate(1, false) == (Request{Kind::Accelerometer, false, 0}));
    EXPECT_TRUE(activations.active().empty());
    // A sensor this HAL does not have.
    EXPECT_TRUE(!activations.activate(2, true));
    EXPECT_TRUE(!activations.batch(2, 20'000'000));
}

TEST(fr26_initialize_turns_every_sensor_off) {
    Activations activations(
        sensorList({hostSensor(Kind::Accelerometer, 16000), hostSensor(Kind::Light, 100000)}));
    activations.activate(1, true);
    activations.activate(4, true);
    const std::vector<Request> off = activations.clear();
    EXPECT_EQ(off.size(), 2u);
    for (const Request& request : off) {
        EXPECT_TRUE(!request.enabled);
    }
    EXPECT_TRUE(activations.active().empty());
    // The default rate is back.
    EXPECT_TRUE(activations.activate(4, true) == (Request{Kind::Light, true, 200000}));
}

TEST(fr26_readings_become_events_on_the_boot_clock_in_order) {
    EventClock clock;
    const std::vector<PlainEvent> events = clock.stamp(
        {
            reading(Kind::Accelerometer, 1000, {0.0f, 0.0f, 9.80665f}),
            reading(Kind::Accelerometer, 3000, {0.0f, 1.0f, 9.0f}),
            reading(Kind::Light, 3000, {320.0f}),
            reading(Kind::RotationVector, 3000, {0.0f, 0.0f, 0.0f, 1.0f}),
            // Too few values for its kind.
            reading(Kind::Gyroscope, 3000, {1.0f}),
        },
        5'000'000'000);
    // The rotation vector's reading gives the legacy orientation too.
    EXPECT_EQ(events.size(), 5u);
    if (events.size() != 5) return;
    // The newest reading is now; the one 2 ms older on the host is 2 ms older here.
    EXPECT_EQ(events[0].timestampNs, 4'998'000'000);
    EXPECT_EQ(events[1].timestampNs, 5'000'000'000);
    EXPECT_EQ(events[0].type, kTypeAccelerometer);
    EXPECT_TRUE(events[0].payload == Payload::Vec3);
    EXPECT_EQ(events[0].values[2], 9.80665f);
    EXPECT_EQ(events[2].type, kTypeLight);
    EXPECT_TRUE(events[2].payload == Payload::Scalar);
    EXPECT_EQ(events[2].values[0], 320.0f);
    EXPECT_EQ(events[3].type, kTypeRotationVector);
    EXPECT_TRUE(events[3].payload == Payload::Data);
    EXPECT_EQ(events[3].values[3], 1.0f);
    // The heading's accuracy is not known.
    EXPECT_EQ(events[3].values[4], -1.0f);

    // A late batch whose clock says earlier still comes after what the framework has.
    const std::vector<PlainEvent> late = clock.stamp({reading(Kind::Light, 0, {1.0f})}, 4'000'000'000);
    EXPECT_EQ(late.size(), 1u);
    if (late.empty()) return;
    EXPECT_TRUE(late[0].timestampNs > events[2].timestampNs);
}

TEST(fr26_events_wrap_around_the_framework_queue) {
    FakeQueue memory(4 * 8);
    EventQueue queue = memory.queue(8);
    EXPECT_EQ(queue.capacityItems(), 4u);
    const uint64_t first[3] = {1, 2, 3};
    EXPECT_EQ(queue.write(first, 3), 3u);
    EXPECT_EQ(memory.write.load(), 24u);
    // The framework reads two.
    memory.read.store(16);
    const uint64_t second[3] = {4, 5, 6};
    EXPECT_EQ(queue.write(second, 3), 3u);
    EXPECT_EQ(memory.write.load(), 48u);
    uint64_t slots[4];
    std::memcpy(slots, memory.ring.data(), sizeof(slots));
    // 4 went in the last slot, 5 and 6 wrapped round to the first two.
    EXPECT_EQ(slots[0], 5u);
    EXPECT_EQ(slots[1], 6u);
    EXPECT_EQ(slots[2], 3u);
    EXPECT_EQ(slots[3], 4u);
    queue.wake(1);
    EXPECT_EQ(memory.flag.load(), 1u);
    EXPECT_EQ(memory.wakes, (std::vector<uint32_t>{1}));
}

TEST(fr26_a_full_queue_drops_events_rather_than_overwrite_them) {
    FakeQueue memory(2 * 8);
    EventQueue queue = memory.queue(8);
    const uint64_t items[3] = {7, 8, 9};
    EXPECT_EQ(queue.write(items, 3), 2u);
    EXPECT_EQ(queue.write(items, 1), 0u);
    uint64_t slots[2];
    std::memcpy(slots, memory.ring.data(), sizeof(slots));
    EXPECT_EQ(slots[0], 7u);
    EXPECT_EQ(slots[1], 8u);
    EXPECT_EQ(memory.write.load(), 16u);
}

TEST(fr26_the_hal_with_no_host_waits_for_the_host_to_listen_and_never_tries_on_a_timer) {
    dsa::device_ports::FakePortNews news;
    std::atomic<int> connects{0};
    {
        HostLink link([](const std::vector<Reading>&) {}, [] {},
                      [&connects] {
                          ++connects;
                          return -1;
                      },
                      news);
        link.start();
        // Nobody serves the port: the HAL tried once and now only waits for the host's word.
        EXPECT_TRUE(news.waitForWaiter(std::chrono::seconds(5)));
        std::this_thread::sleep_for(std::chrono::milliseconds(600));
        EXPECT_EQ(connects.load(), 1);
        EXPECT_EQ(news.looks(), 1u);

        // The host listens on a device port again: the HAL tries at once.
        news.portListening();
        const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(5);
        while (connects.load() < 2 && std::chrono::steady_clock::now() < deadline) {
            std::this_thread::sleep_for(std::chrono::milliseconds(5));
        }
        EXPECT_EQ(connects.load(), 2);
        EXPECT_TRUE(news.waitForWaiter(std::chrono::seconds(5)));
    }
    // Leaving the scope closed the link while it waited, at once.
    EXPECT_EQ(connects.load(), 2);
}

TEST(fr26_the_new_kinds_are_the_protocols_numbers) {
    namespace v1 = ::dsa::control::v1;
    EXPECT_EQ(static_cast<int32_t>(Kind::MagneticField), static_cast<int32_t>(v1::SENSOR_KIND_MAGNETIC_FIELD));
    EXPECT_EQ(static_cast<int32_t>(Kind::Pressure), static_cast<int32_t>(v1::SENSOR_KIND_PRESSURE));
    EXPECT_EQ(static_cast<int32_t>(Kind::Proximity), static_cast<int32_t>(v1::SENSOR_KIND_PROXIMITY));
    EXPECT_EQ(static_cast<int32_t>(Kind::HingeAngle), static_cast<int32_t>(v1::SENSOR_KIND_HINGE_ANGLE));
    // The host's list of them decodes.
    v1::Envelope envelope;
    v1::SensorDescription* hinge = envelope.mutable_sensor_list()->add_sensors();
    hinge->set_kind(v1::SENSOR_KIND_HINGE_ANGLE);
    hinge->set_max_range(360.0f);
    const std::string bytes = envelope.SerializeAsString();
    const HostMessage message = decodeHostFrame(reinterpret_cast<const uint8_t*>(bytes.data()), bytes.size());
    const auto* list = std::get_if<SensorListMessage>(&message);
    EXPECT_TRUE(list != nullptr);
    if (list == nullptr || list->sensors.empty()) return;
    EXPECT_TRUE(list->sensors[0].kind == Kind::HingeAngle);
    EXPECT_EQ(list->sensors[0].maxRange, 360.0f);
}

TEST(fr26_the_new_kinds_match_the_protocol_vectors) {
    EXPECT_EQ(encodeActivate(Kind::HingeAngle, true, 100000), vector("sensor_activate_hinge_angle"));
    const std::vector<uint8_t> listBytes = vector("sensor_list_more_kinds");
    const HostMessage listMessage = decodeHostFrame(listBytes.data(), listBytes.size());
    const auto* list = std::get_if<SensorListMessage>(&listMessage);
    EXPECT_TRUE(list != nullptr);
    if (list == nullptr || list->sensors.size() != 4) return;
    EXPECT_TRUE(list->sensors[0].kind == Kind::MagneticField);
    EXPECT_EQ(list->sensors[0].maxRange, 4912.0f);
    EXPECT_EQ(list->sensors[0].minIntervalUs, 20000u);
    EXPECT_TRUE(list->sensors[1].kind == Kind::Pressure);
    EXPECT_TRUE(list->sensors[2].kind == Kind::Proximity);
    EXPECT_EQ(list->sensors[2].maxRange, 5.0f);
    EXPECT_TRUE(list->sensors[3].kind == Kind::HingeAngle);
    EXPECT_EQ(list->sensors[3].maxRange, 360.0f);
    const std::vector<uint8_t> readingBytes = vector("sensor_readings_more_kinds");
    const HostMessage readingMessage = decodeHostFrame(readingBytes.data(), readingBytes.size());
    const auto* readings = std::get_if<ReadingsMessage>(&readingMessage);
    EXPECT_TRUE(readings != nullptr);
    if (readings == nullptr || readings->readings.size() != 4) return;
    EXPECT_TRUE(readings->readings[0].kind == Kind::MagneticField);
    EXPECT_EQ(readings->readings[0].values, (std::vector<float>{12.5f, -20.0f, -40.25f, 2.0f}));
    EXPECT_EQ(readings->readings[1].values, (std::vector<float>{1013.25f}));
    EXPECT_EQ(readings->readings[2].values, (std::vector<float>{0.0f}));
    EXPECT_TRUE(readings->readings[3].kind == Kind::HingeAngle);
    EXPECT_EQ(readings->readings[3].timestampUs, 3000u);
    EXPECT_EQ(readings->readings[3].values, (std::vector<float>{135.0f}));
}

TEST(fr26_magnetometer_barometer_proximity_and_hinge_become_android_sensors) {
    const std::vector<SensorDef> list = sensorList({
        hostSensor(Kind::HingeAngle, 0),
        hostSensor(Kind::Proximity, 0),
        hostSensor(Kind::Pressure, 100000),
        hostSensor(Kind::MagneticField, 20000),
    });
    EXPECT_EQ(list.size(), 4u);
    if (list.size() != 4) return;
    EXPECT_EQ(list[0].handle, 5);
    EXPECT_EQ(list[0].type, kTypeMagneticField);
    EXPECT_EQ(list[0].typeAsString, std::string("android.sensor.magnetic_field"));
    EXPECT_EQ(list[0].flags, kFlagContinuous);
    EXPECT_EQ(list[1].type, kTypePressure);
    EXPECT_EQ(list[1].typeAsString, std::string("android.sensor.pressure"));
    EXPECT_EQ(list[1].flags, kFlagContinuous);
    EXPECT_EQ(list[2].type, kTypeProximity);
    EXPECT_EQ(list[2].typeAsString, std::string("android.sensor.proximity"));
    EXPECT_EQ(list[3].type, kTypeHingeAngle);
    EXPECT_EQ(list[3].typeAsString, std::string("android.sensor.hinge_angle"));
    // Android's getDefaultSensor gives apps only the wake-up proximity and hinge sensors.
    EXPECT_EQ(list[2].flags, kFlagOnChange | kFlagWakeUp);
    EXPECT_EQ(list[3].flags, kFlagOnChange | kFlagWakeUp);
    EXPECT_TRUE(isWakeUp(list[2]));
    EXPECT_TRUE(isWakeUp(list[3]));
    EXPECT_TRUE(!isWakeUp(list[0]));
}

TEST(fr26_the_new_readings_become_events_in_android_units) {
    EventClock clock;
    const std::vector<PlainEvent> events = clock.stamp(
        {
            // Microtesla, then the calibration: medium.
            reading(Kind::MagneticField, 1000, {12.5f, -20.0f, -40.25f, 2.0f}),
            reading(Kind::Pressure, 1000, {1013.25f}),
            reading(Kind::Proximity, 1000, {0.0f}),
            reading(Kind::HingeAngle, 1000, {135.0f}),
            // A calibration past Android's range is clamped to it.
            reading(Kind::MagneticField, 2000, {1.0f, 2.0f, 3.0f, 9.0f}),
            // Too few values: a magnetic field without its calibration.
            reading(Kind::MagneticField, 2000, {1.0f, 2.0f, 3.0f}),
        },
        5'000'000'000);
    EXPECT_EQ(events.size(), 5u);
    if (events.size() != 5) return;
    EXPECT_EQ(events[0].type, kTypeMagneticField);
    EXPECT_TRUE(events[0].payload == Payload::Vec3);
    EXPECT_EQ(events[0].values[0], 12.5f);
    EXPECT_EQ(events[0].values[1], -20.0f);
    EXPECT_EQ(events[0].values[2], -40.25f);
    EXPECT_EQ(events[0].status, 2);
    EXPECT_EQ(events[1].type, kTypePressure);
    EXPECT_TRUE(events[1].payload == Payload::Scalar);
    EXPECT_EQ(events[1].values[0], 1013.25f);
    EXPECT_EQ(events[2].type, kTypeProximity);
    EXPECT_TRUE(events[2].payload == Payload::Scalar);
    EXPECT_EQ(events[2].values[0], 0.0f);
    EXPECT_EQ(events[3].type, kTypeHingeAngle);
    EXPECT_EQ(events[3].values[0], 135.0f);
    EXPECT_EQ(events[4].status, kStatusHigh);
    // Other sensors' events stay as sure as before.
    const std::vector<PlainEvent> accel = clock.stamp({reading(Kind::Accelerometer, 3000, {0.0f, 0.0f, 9.8f})}, 6'000'000'000);
    EXPECT_EQ(accel.size(), 1u);
    if (accel.empty()) return;
    EXPECT_EQ(accel[0].status, kStatusHigh);
}

TEST(fr26_a_host_orientation_sensor_gives_old_compass_apps_the_legacy_orientation) {
    // Without the host's orientation sensor there is no legacy orientation from the HAL:
    // Android's sensor service makes its own from the motion sensors, if it has them.
    const std::vector<SensorDef> without = sensorList({hostSensor(Kind::Accelerometer, 16000)});
    for (const SensorDef& def : without) {
        EXPECT_TRUE(def.type != kTypeOrientation);
    }
    const std::vector<SensorDef> list = sensorList({hostSensor(Kind::RotationVector, 16000)});
    EXPECT_EQ(list.size(), 2u);
    if (list.size() != 2) return;
    const SensorDef& orientation = list[1];
    EXPECT_EQ(orientation.handle, kOrientationHandle);
    EXPECT_EQ(orientation.type, kTypeOrientation);
    EXPECT_EQ(orientation.typeAsString, std::string("android.sensor.orientation"));
    EXPECT_EQ(orientation.flags, kFlagContinuous);
    EXPECT_EQ(orientation.maxRange, 360.0f);
    EXPECT_EQ(orientation.minDelayUs, 16000);
    EXPECT_TRUE(kindOfHandle(kOrientationHandle) == Kind::RotationVector);
}

TEST(fr26_the_legacy_orientation_is_android_s_own_azimuth_pitch_and_roll) {
    const float h = half();
    auto near = [](float a, float b) { return std::fabs(a - b) < 0.01f; };
    // Flat, the top edge to the north.
    std::array<float, 3> o = legacyOrientation(0, 0, 0, 1);
    EXPECT_TRUE(near(o[0], 0) && near(o[1], 0) && near(o[2], 0));
    // Flat, turned a quarter clockwise seen from above: the top edge to the east.
    o = legacyOrientation(0, 0, -h, h);
    EXPECT_TRUE(near(o[0], 90));
    // A quarter counter-clockwise: to the west, as 270 rather than -90.
    o = legacyOrientation(0, 0, h, h);
    EXPECT_TRUE(near(o[0], 270));
    // Top edge raised a quarter (about x, y towards z): the z axis moves away from y, so the
    // pitch is negative, as Android's legacy orientation has it.
    o = legacyOrientation(h, 0, 0, h);
    EXPECT_TRUE(near(o[1], -90));
    // Right edge lowered a quarter (about y, z towards x): a roll of -90 degrees, the sign
    // Android's service gives (the arcsine of the matrix entry 2(xz - yw)).
    o = legacyOrientation(0, h, 0, h);
    EXPECT_TRUE(near(o[2], -90));
}

TEST(fr26_the_legacy_orientation_and_the_rotation_vector_share_the_host_sensor) {
    Activations activations(sensorList({hostSensor(Kind::RotationVector, 16000)}));
    const int32_t rotation = handleOf(Kind::RotationVector);
    // The legacy orientation alone runs the host's orientation sensor.
    activations.batch(kOrientationHandle, 100'000'000);
    EXPECT_TRUE(activations.activate(kOrientationHandle, true) == (Request{Kind::RotationVector, true, 100000}));
    // Both on: the faster rate.
    activations.batch(rotation, 20'000'000);
    EXPECT_TRUE(activations.activate(rotation, true) == (Request{Kind::RotationVector, true, 20000}));
    EXPECT_EQ(activations.active().size(), 1u);
    // One off: the host's sensor keeps running for the other, at its rate.
    EXPECT_TRUE(activations.activate(rotation, false) == (Request{Kind::RotationVector, true, 100000}));
    // Both off: it stops.
    EXPECT_TRUE(activations.activate(kOrientationHandle, false) == (Request{Kind::RotationVector, false, 0}));
    activations.activate(rotation, true);
    activations.activate(kOrientationHandle, true);
    EXPECT_EQ(activations.clear().size(), 1u);

    // One reading gives both events, each sensor's own.
    EventClock clock;
    const std::vector<PlainEvent> events =
        clock.stamp({reading(Kind::RotationVector, 1000, {0.0f, 0.0f, -half(), half()})}, 5'000'000'000);
    EXPECT_EQ(events.size(), 2u);
    if (events.size() != 2) return;
    EXPECT_EQ(events[0].handle, rotation);
    EXPECT_EQ(events[1].handle, kOrientationHandle);
    EXPECT_EQ(events[1].type, kTypeOrientation);
    EXPECT_TRUE(events[1].payload == Payload::Vec3);
    EXPECT_EQ(events[1].status, kStatusHigh);
    EXPECT_TRUE(std::fabs(events[1].values[0] - 90.0f) < 0.01f);
    EXPECT_EQ(events[1].timestampNs, events[0].timestampNs);
}

TEST(fr26_the_framework_says_through_its_wake_lock_queue_how_many_wake_up_events_it_handled) {
    std::atomic<uint64_t> read{0};
    std::atomic<uint64_t> write{0};
    std::vector<uint8_t> ring(4 * sizeof(int32_t), 0);
    std::atomic<uint32_t> flag{0};
    WakeLockQueue queue(&read, &write, ring.data(), ring.size(), &flag);
    EXPECT_EQ(queue.take(), 0u);
    // The framework writes 2, then 1, the second wrapping round the ring's end.
    read.store(12);
    write.store(12);
    const int32_t two = 2;
    const int32_t one = 1;
    std::memcpy(ring.data() + 12, &two, sizeof(two));
    std::memcpy(ring.data(), &one, sizeof(one));
    write.store(20);
    EXPECT_EQ(queue.take(), 3u);
    EXPECT_EQ(read.load(), 20u);
    EXPECT_EQ(queue.take(), 0u);
    // A bit already set is taken at once, and cleared.
    queue.wake(1);
    EXPECT_EQ(queue.wait(1 | (1u << 31)), 1u);
    EXPECT_EQ(flag.load(), 0u);
}

TEST(fr26_the_wake_lock_is_held_until_every_wake_up_event_is_handled) {
    WakeUpCount count;
    EXPECT_TRUE(!count.deadline().has_value());
    count.written(2, 0);
    EXPECT_EQ(count.pending(), 2u);
    EXPECT_TRUE(!count.handled(1));
    EXPECT_TRUE(count.handled(1));
    // A count the HAL did not make never leaves it waiting for more.
    count.written(1, 0);
    EXPECT_TRUE(count.handled(5));
    EXPECT_EQ(count.pending(), 0u);
    count.written(3, 0);
    count.reset();
    EXPECT_EQ(count.pending(), 0u);
}

TEST(fr26_the_wake_lock_goes_a_second_after_the_last_wake_up_event_the_framework_did_not_answer) {
    WakeUpCount count;
    count.written(0, 0);
    // No event, no deadline: the waiting thread sleeps without one.
    EXPECT_TRUE(!count.deadline().has_value());
    count.written(1, 5'000'000'000);
    EXPECT_TRUE(count.deadline().has_value());
    if (!count.deadline()) return;
    EXPECT_EQ(*count.deadline(), 6'000'000'000);
    // Another event before then moves the deadline on.
    count.written(1, 5'500'000'000);
    EXPECT_TRUE(!count.expire(6'000'000'000));
    EXPECT_EQ(count.pending(), 2u);
    EXPECT_TRUE(count.expire(6'500'000'000));
    EXPECT_EQ(count.pending(), 0u);
    EXPECT_TRUE(!count.deadline().has_value());
    // Handled in time: nothing is left to expire.
    count.written(1, 7'000'000'000);
    EXPECT_TRUE(count.handled(1));
    EXPECT_TRUE(!count.expire(9'000'000'000));
}

TEST(fr26_a_wait_on_the_wake_lock_queue_ends_at_its_deadline) {
    std::atomic<uint64_t> read{0};
    std::atomic<uint64_t> write{0};
    std::vector<uint8_t> ring(4 * sizeof(int32_t), 0);
    std::atomic<uint32_t> flag{0};
    WakeLockQueue queue(&read, &write, ring.data(), ring.size(), &flag);
    // A deadline already past: no bit, and no sleep.
    EXPECT_EQ(queue.wait(1, monotonicNowNs() - 1), 0u);
    // A bit set before the deadline is returned.
    queue.wake(1);
    EXPECT_EQ(queue.wait(1, monotonicNowNs() + 1'000'000'000), 1u);
}

int main(int argc, char** argv) {
    if (argc != 2) {
        std::fprintf(stderr, "usage: %s <dsa/protocol>\n", argv[0]);
        return 2;
    }
    gProtocolDir = argv[1];
    return ::dsa::test::runAll();
}
