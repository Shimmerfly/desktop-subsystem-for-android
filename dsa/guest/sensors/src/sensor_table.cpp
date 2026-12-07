// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "sensor_table.h"

#include <algorithm>
#include <cmath>
#include <set>

namespace dsa::sensors {

namespace {

struct KindInfo {
    int32_t type;
    const char* typeAsString;
    int32_t flags;
    size_t valueCount;
    Payload payload;
};

KindInfo infoOf(Kind kind) {
    switch (kind) {
        case Kind::Accelerometer:
            return {kTypeAccelerometer, "android.sensor.accelerometer", kFlagContinuous, 3, Payload::Vec3};
        case Kind::Gyroscope:
            return {kTypeGyroscope, "android.sensor.gyroscope", kFlagContinuous, 3, Payload::Vec3};
        case Kind::RotationVector:
            return {kTypeRotationVector, "android.sensor.rotation_vector", kFlagContinuous, 4, Payload::Data};
        case Kind::Light:
            return {kTypeLight, "android.sensor.light", kFlagOnChange, 1, Payload::Scalar};
        case Kind::MagneticField:
            // x, y, z, then the calibration, which the event carries as its status.
            return {kTypeMagneticField, "android.sensor.magnetic_field", kFlagContinuous, 4, Payload::Vec3};
        case Kind::Pressure:
            return {kTypePressure, "android.sensor.pressure", kFlagContinuous, 1, Payload::Scalar};
        case Kind::Proximity:
            return {kTypeProximity, "android.sensor.proximity", kFlagOnChange | kFlagWakeUp, 1, Payload::Scalar};
        case Kind::HingeAngle:
            return {kTypeHingeAngle, "android.sensor.hinge_angle", kFlagOnChange | kFlagWakeUp, 1, Payload::Scalar};
    }
    return {kTypeMetaData, "", kFlagContinuous, 0, Payload::Scalar};
}

uint32_t clampInterval(int64_t periodNs, int32_t minDelayUs) {
    int64_t us = periodNs / 1000;
    us = std::max<int64_t>(us, minDelayUs);
    us = std::min<int64_t>(us, kMaxDelayUs);
    return static_cast<uint32_t>(std::max<int64_t>(us, 0));
}

}  // namespace

int32_t handleOf(Kind kind) { return static_cast<int32_t>(kind); }

bool isWakeUp(const SensorDef& def) { return (def.flags & kFlagWakeUp) != 0; }

std::optional<Kind> kindOfHandle(int32_t handle) {
    if (handle == kOrientationHandle) {
        return Kind::RotationVector;
    }
    if (handle < static_cast<int32_t>(Kind::Accelerometer) || handle > static_cast<int32_t>(Kind::HingeAngle)) {
        return std::nullopt;
    }
    return static_cast<Kind>(handle);
}

std::vector<SensorDef> sensorList(const std::vector<HostSensor>& host) {
    std::vector<SensorDef> list;
    for (const HostSensor& sensor : host) {
        const int32_t handle = handleOf(sensor.kind);
        const bool seen = std::any_of(list.begin(), list.end(), [&](const SensorDef& d) { return d.handle == handle; });
        if (seen || !kindOfHandle(handle)) {
            continue;
        }
        const KindInfo info = infoOf(sensor.kind);
        SensorDef def;
        def.handle = handle;
        def.type = info.type;
        def.name = sensor.name.empty() ? std::string("DSA ") + info.typeAsString : sensor.name;
        def.vendor = sensor.vendor.empty() ? "DSA" : sensor.vendor;
        def.typeAsString = info.typeAsString;
        def.maxRange = sensor.maxRange;
        def.resolution = sensor.resolution;
        // The host's sensor draws the host's power, not the guest's.
        def.powerMa = 0.001f;
        const int32_t minDelayUs =
            static_cast<int32_t>(std::min<uint32_t>(sensor.minIntervalUs, static_cast<uint32_t>(kMaxDelayUs)));
        def.minDelayUs = minDelayUs;
        def.maxDelayUs = kMaxDelayUs;
        def.flags = info.flags;
        list.push_back(def);
        if (sensor.kind == Kind::RotationVector) {
            SensorDef orientation = def;
            orientation.handle = kOrientationHandle;
            orientation.type = kTypeOrientation;
            orientation.typeAsString = "android.sensor.orientation";
            orientation.name = def.name + " (azimuth, pitch, roll)";
            orientation.maxRange = 360.0f;
            orientation.resolution = 1.0f / 256.0f;
            orientation.flags = kFlagContinuous;
            list.push_back(std::move(orientation));
        }
    }
    std::sort(list.begin(), list.end(), [](const SensorDef& a, const SensorDef& b) { return a.handle < b.handle; });
    return list;
}

Activations::Activations(const std::vector<SensorDef>& sensors) {
    for (const SensorDef& def : sensors) {
        const std::optional<Kind> kind = kindOfHandle(def.handle);
        if (!kind) {
            continue;
        }
        State state{*kind};
        state.minDelayUs = def.minDelayUs;
        mSensors.emplace(def.handle, state);
    }
}

Request Activations::request(Kind kind) const {
    Request request{kind, false, 0};
    for (const auto& [handle, state] : mSensors) {
        if (state.kind != kind || !state.enabled) {
            continue;
        }
        const uint32_t interval = clampInterval(state.periodNs, state.minDelayUs);
        request.intervalUs = request.enabled ? std::min(request.intervalUs, interval) : interval;
        request.enabled = true;
    }
    return request;
}

bool Activations::has(int32_t handle) const { return mSensors.count(handle) != 0; }

bool Activations::enabled(int32_t handle) const {
    auto found = mSensors.find(handle);
    return found != mSensors.end() && found->second.enabled;
}

std::optional<Request> Activations::activate(int32_t handle, bool enabled) {
    auto found = mSensors.find(handle);
    if (found == mSensors.end()) {
        return std::nullopt;
    }
    found->second.enabled = enabled;
    return request(found->second.kind);
}

std::optional<Request> Activations::batch(int32_t handle, int64_t samplingPeriodNs) {
    auto found = mSensors.find(handle);
    if (found == mSensors.end()) {
        return std::nullopt;
    }
    found->second.periodNs = samplingPeriodNs > 0 ? samplingPeriodNs : kDefaultPeriodNs;
    if (!found->second.enabled) {
        return std::nullopt;
    }
    return request(found->second.kind);
}

std::vector<Request> Activations::active() const {
    std::vector<Request> on;
    std::set<Kind> asked;
    for (const auto& [handle, state] : mSensors) {
        if (state.enabled && asked.insert(state.kind).second) {
            on.push_back(request(state.kind));
        }
    }
    return on;
}

std::vector<Request> Activations::clear() {
    std::vector<Request> off;
    std::set<Kind> asked;
    for (auto& [handle, state] : mSensors) {
        if (state.enabled && asked.insert(state.kind).second) {
            off.push_back(Request{state.kind, false, 0});
        }
        state.enabled = false;
        state.periodNs = kDefaultPeriodNs;
    }
    return off;
}

std::array<float, 3> legacyOrientation(float xf, float yf, float zf, float wf) {
    // A rotation vector in floats is a unit quaternion only to a float's precision, and the
    // arcsine of the roll moves fast near a quarter turn: 1 - 6e-8 is 0.02 degrees from it.
    // So the quaternion is made unit in doubles first, as the angles of a true rotation.
    double x = xf, y = yf, z = zf, w = wf;
    const double length = std::sqrt(x * x + y * y + z * z + w * w);
    if (length > 0.0) {
        x /= length;
        y /= length;
        z /= length;
        w /= length;
    }
    // The entries of quatToMatrix that OrientationSensor reads, under the same names.
    const double r00 = 1.0 - 2.0 * y * y - 2.0 * z * z;
    const double r10 = 2.0 * x * y + 2.0 * z * w;
    const double r20 = 2.0 * x * z - 2.0 * y * w;
    const double r21 = 2.0 * y * z + 2.0 * x * w;
    const double r22 = 1.0 - 2.0 * x * x - 2.0 * y * y;
    constexpr double kRadToDeg = 180.0 / 3.14159265358979323846;
    double azimuth = std::atan2(-r10, r00) * kRadToDeg;
    if (azimuth < 0) {
        azimuth += 360.0;
    }
    const double pitch = std::atan2(-r21, r22) * kRadToDeg;
    const double roll = std::asin(std::min(1.0, std::max(-1.0, r20))) * kRadToDeg;
    return {static_cast<float>(azimuth), static_cast<float>(pitch), static_cast<float>(roll)};
}

std::vector<PlainEvent> EventClock::stamp(const std::vector<Reading>& readings, int64_t nowNs) {
    std::vector<PlainEvent> events;
    if (readings.empty()) {
        return events;
    }
    uint64_t newestUs = 0;
    for (const Reading& reading : readings) {
        newestUs = std::max(newestUs, reading.timestampUs);
    }
    for (const Reading& reading : readings) {
        const KindInfo info = infoOf(reading.kind);
        if (info.valueCount == 0 || reading.values.size() < info.valueCount) {
            continue;
        }
        PlainEvent event;
        event.handle = handleOf(reading.kind);
        event.type = info.type;
        event.payload = info.payload;
        const int64_t ageNs = static_cast<int64_t>(newestUs - reading.timestampUs) * 1000;
        int64_t timestamp = nowNs - ageNs;
        auto last = mLast.find(event.handle);
        if (last != mLast.end() && timestamp <= last->second) {
            timestamp = last->second + 1;
        }
        mLast[event.handle] = timestamp;
        event.timestampNs = timestamp;
        for (size_t i = 0; i < info.valueCount; ++i) {
            event.values[i] = reading.values[i];
        }
        if (reading.kind == Kind::RotationVector) {
            // The heading's accuracy: not known.
            event.values[4] = -1.0f;
            // The legacy orientation the same reading gives, at the same time.
            PlainEvent orientation;
            orientation.handle = kOrientationHandle;
            orientation.type = kTypeOrientation;
            orientation.payload = Payload::Vec3;
            orientation.status = kStatusHigh;
            const std::array<float, 3> angles =
                legacyOrientation(event.values[0], event.values[1], event.values[2], event.values[3]);
            orientation.values[0] = angles[0];
            orientation.values[1] = angles[1];
            orientation.values[2] = angles[2];
            int64_t at = timestamp;
            auto lastOrientation = mLast.find(kOrientationHandle);
            if (lastOrientation != mLast.end() && at <= lastOrientation->second) {
                at = lastOrientation->second + 1;
            }
            mLast[kOrientationHandle] = at;
            orientation.timestampNs = at;
            events.push_back(event);
            events.push_back(orientation);
            continue;
        }
        if (reading.kind == Kind::MagneticField) {
            // The host's calibration, which Android's compass apps read as the accuracy.
            const int32_t status = static_cast<int32_t>(reading.values[3]);
            event.status = std::min(std::max(status, kStatusUnreliable), kStatusHigh);
            event.values[3] = 0.0f;
        }
        events.push_back(event);
    }
    return events;
}

}  // namespace dsa::sensors
