// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "thermal_service.h"

#include <algorithm>

#include "temperatures.h"

namespace dsa::thermal {

using aidl::android::hardware::thermal::ThrottlingSeverity;

namespace {

ndk::ScopedAStatus refused(const char* why) {
    return ndk::ScopedAStatus::fromExceptionCodeWithMessage(EX_ILLEGAL_ARGUMENT, why);
}

// The framework relies on hearing of a listener given twice, or taken back without having been
// given.
template <typename Callback>
ndk::ScopedAStatus add(std::mutex& lock, std::vector<std::shared_ptr<Callback>>& listeners,
                       const std::shared_ptr<Callback>& callback) {
    if (!callback) {
        return refused("Invalid nullptr callback");
    }
    std::lock_guard<std::mutex> guard(lock);
    for (const auto& known : listeners) {
        if (known->asBinder() == callback->asBinder()) {
            return refused("Callback already registered");
        }
    }
    listeners.push_back(callback);
    return ndk::ScopedAStatus::ok();
}

template <typename Callback>
ndk::ScopedAStatus remove(std::mutex& lock, std::vector<std::shared_ptr<Callback>>& listeners,
                          const std::shared_ptr<Callback>& callback) {
    if (!callback) {
        return refused("Invalid nullptr callback");
    }
    std::lock_guard<std::mutex> guard(lock);
    const auto gone = std::remove_if(listeners.begin(), listeners.end(), [&](const auto& known) {
        return known->asBinder() == callback->asBinder();
    });
    if (gone == listeners.end()) {
        return refused("Callback wasn't registered");
    }
    listeners.erase(gone, listeners.end());
    return ndk::ScopedAStatus::ok();
}

Thermal::Temperature temperature(const Sensor& sensor) {
    Thermal::Temperature value;
    value.type = static_cast<Thermal::TemperatureType>(sensor.type);
    value.name = sensor.name;
    value.value = sensor.celsius;
    value.throttlingStatus = ThrottlingSeverity::NONE;
    return value;
}

Thermal::TemperatureThreshold threshold(const Sensor& sensor) {
    Thermal::TemperatureThreshold value;
    value.type = static_cast<Thermal::TemperatureType>(sensor.type);
    value.name = sensor.name;
    value.hotThrottlingThresholds.assign(kHotThresholds.begin(), kHotThresholds.end());
    return value;
}

}  // namespace

ndk::ScopedAStatus Thermal::getCoolingDevices(std::vector<CoolingDevice>* devices) {
    devices->clear();
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Thermal::getCoolingDevicesWithType(CoolingType, std::vector<CoolingDevice>* devices) {
    devices->clear();
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Thermal::getTemperatures(std::vector<Temperature>* temperatures) {
    temperatures->clear();
    for (const Sensor& sensor : kSensors) {
        temperatures->push_back(temperature(sensor));
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Thermal::getTemperaturesWithType(TemperatureType type, std::vector<Temperature>* temperatures) {
    temperatures->clear();
    for (const Sensor& sensor : sensorsOf(static_cast<int32_t>(type))) {
        temperatures->push_back(temperature(sensor));
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Thermal::getTemperatureThresholds(std::vector<TemperatureThreshold>* thresholds) {
    thresholds->clear();
    for (const Sensor& sensor : kSensors) {
        thresholds->push_back(threshold(sensor));
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Thermal::getTemperatureThresholdsWithType(TemperatureType type,
                                                             std::vector<TemperatureThreshold>* thresholds) {
    thresholds->clear();
    for (const Sensor& sensor : sensorsOf(static_cast<int32_t>(type))) {
        thresholds->push_back(threshold(sensor));
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Thermal::registerThermalChangedCallback(const std::shared_ptr<IThermalChangedCallback>& callback) {
    return add(mLock, mListeners, callback);
}

ndk::ScopedAStatus Thermal::registerThermalChangedCallbackWithType(
    const std::shared_ptr<IThermalChangedCallback>& callback, TemperatureType) {
    return add(mLock, mListeners, callback);
}

ndk::ScopedAStatus Thermal::unregisterThermalChangedCallback(
    const std::shared_ptr<IThermalChangedCallback>& callback) {
    return remove(mLock, mListeners, callback);
}

ndk::ScopedAStatus Thermal::registerCoolingDeviceChangedCallbackWithType(
    const std::shared_ptr<ICoolingDeviceChangedCallback>& callback, CoolingType) {
    return add(mLock, mCoolingListeners, callback);
}

ndk::ScopedAStatus Thermal::unregisterCoolingDeviceChangedCallback(
    const std::shared_ptr<ICoolingDeviceChangedCallback>& callback) {
    return remove(mLock, mCoolingListeners, callback);
}

ndk::ScopedAStatus Thermal::forecastSkinTemperature(int32_t, float*) {
    return ndk::ScopedAStatus::fromExceptionCode(EX_UNSUPPORTED_OPERATION);
}

}  // namespace dsa::thermal
