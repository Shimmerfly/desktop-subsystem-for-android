// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The temperatures the guest has: a cool device's, which never change. The host keeps itself cool
// and slows its processors itself, so Android has nothing to do about heat, and an app that asks
// hears that nothing is wrong. They are the values of AOSP's example thermal HAL, which the image
// had before.

#pragma once

#include <array>
#include <cstdint>
#include <vector>

namespace dsa::thermal {

struct Sensor {
    const char* name;
    // TemperatureType: BATTERY is 2 and SKIN is 3.
    int32_t type;
    float celsius;
};

inline constexpr int32_t kBatteryType = 2;
inline constexpr int32_t kSkinType = 3;

inline constexpr std::array<Sensor, 2> kSensors{{
    {"skin", kSkinType, 30.1f},
    {"battery", kBatteryType, 30.2f},
}};

// The temperature at which each step of throttling begins, from NONE to SHUTDOWN.
inline constexpr std::array<float, 7> kHotThresholds{30.0f, 31.0f, 32.0f, 33.0f, 34.0f, 35.0f, 36.0f};

// The sensors of one type.
inline std::vector<Sensor> sensorsOf(int32_t type) {
    std::vector<Sensor> found;
    for (const Sensor& sensor : kSensors) {
        if (sensor.type == type) {
            found.push_back(sensor);
        }
    }
    return found;
}

}  // namespace dsa::thermal
