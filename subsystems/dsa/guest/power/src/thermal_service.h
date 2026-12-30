// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// dsa-power's IThermal (android.hardware.thermal, version 3). The guest's temperatures never
// change (temperatures.h), so a listener is kept and never called.

#pragma once

#include <memory>
#include <mutex>
#include <vector>

#include <aidl/android/hardware/thermal/BnThermal.h>

namespace dsa::thermal {

class Thermal : public aidl::android::hardware::thermal::BnThermal {
   public:
    using CoolingDevice = aidl::android::hardware::thermal::CoolingDevice;
    using CoolingType = aidl::android::hardware::thermal::CoolingType;
    using ICoolingDeviceChangedCallback = aidl::android::hardware::thermal::ICoolingDeviceChangedCallback;
    using IThermalChangedCallback = aidl::android::hardware::thermal::IThermalChangedCallback;
    using Temperature = aidl::android::hardware::thermal::Temperature;
    using TemperatureThreshold = aidl::android::hardware::thermal::TemperatureThreshold;
    using TemperatureType = aidl::android::hardware::thermal::TemperatureType;

    ndk::ScopedAStatus getCoolingDevices(std::vector<CoolingDevice>* devices) override;
    ndk::ScopedAStatus getCoolingDevicesWithType(CoolingType type, std::vector<CoolingDevice>* devices) override;
    ndk::ScopedAStatus getTemperatures(std::vector<Temperature>* temperatures) override;
    ndk::ScopedAStatus getTemperaturesWithType(TemperatureType type, std::vector<Temperature>* temperatures) override;
    ndk::ScopedAStatus getTemperatureThresholds(std::vector<TemperatureThreshold>* thresholds) override;
    ndk::ScopedAStatus getTemperatureThresholdsWithType(TemperatureType type,
                                                        std::vector<TemperatureThreshold>* thresholds) override;
    ndk::ScopedAStatus registerThermalChangedCallback(
        const std::shared_ptr<IThermalChangedCallback>& callback) override;
    ndk::ScopedAStatus registerThermalChangedCallbackWithType(
        const std::shared_ptr<IThermalChangedCallback>& callback, TemperatureType type) override;
    ndk::ScopedAStatus unregisterThermalChangedCallback(
        const std::shared_ptr<IThermalChangedCallback>& callback) override;
    ndk::ScopedAStatus registerCoolingDeviceChangedCallbackWithType(
        const std::shared_ptr<ICoolingDeviceChangedCallback>& callback, CoolingType type) override;
    ndk::ScopedAStatus unregisterCoolingDeviceChangedCallback(
        const std::shared_ptr<ICoolingDeviceChangedCallback>& callback) override;
    ndk::ScopedAStatus forecastSkinTemperature(int32_t forecastSeconds, float* celsius) override;

   private:
    std::mutex mLock;
    std::vector<std::shared_ptr<IThermalChangedCallback>> mListeners;
    std::vector<std::shared_ptr<ICoolingDeviceChangedCallback>> mCoolingListeners;
};

}  // namespace dsa::thermal
