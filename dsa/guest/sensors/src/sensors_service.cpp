// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "sensors_service.h"

#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#include <algorithm>
#include <cstddef>
#include <utility>

#include "log.h"
#include "sensor_messages.h"

namespace dsa::sensors {

using aidl::android::hardware::sensors::Event;
using aidl::android::hardware::sensors::ISensors;
using aidl::android::hardware::sensors::SensorInfo;
using aidl::android::hardware::sensors::SensorStatus;
using aidl::android::hardware::sensors::SensorType;
using EventPayload = Event::EventPayload;

namespace {

// libfmq's grantor order in a queue's descriptor.
constexpr size_t kReadCounter = 0;
constexpr size_t kWriteCounter = 1;
constexpr size_t kRing = 2;
constexpr size_t kFlagWord = 3;

int64_t bootTimeNs() {
    timespec now{};
    clock_gettime(CLOCK_BOOTTIME, &now);
    return static_cast<int64_t>(now.tv_sec) * 1'000'000'000 + now.tv_nsec;
}

Event toEvent(const PlainEvent& plain) {
    Event event;
    event.timestamp = plain.timestampNs;
    event.sensorHandle = plain.handle;
    event.sensorType = static_cast<SensorType>(plain.type);
    switch (plain.payload) {
        case Payload::Vec3: {
            EventPayload::Vec3 vec;
            vec.x = plain.values[0];
            vec.y = plain.values[1];
            vec.z = plain.values[2];
            vec.status = static_cast<SensorStatus>(plain.status);
            event.payload.set<EventPayload::Tag::vec3>(vec);
            break;
        }
        case Payload::Data: {
            EventPayload::Data data;
            for (size_t i = 0; i < plain.values.size(); ++i) {
                data.values[i] = plain.values[i];
            }
            event.payload.set<EventPayload::Tag::data>(data);
            break;
        }
        case Payload::Scalar:
            event.payload.set<EventPayload::Tag::scalar>(plain.values[0]);
            break;
    }
    return event;
}

Event flushComplete(int32_t handle) {
    Event event;
    event.timestamp = 0;
    event.sensorHandle = handle;
    event.sensorType = SensorType::META_DATA;
    EventPayload::MetaData meta;
    meta.what = EventPayload::MetaData::MetaDataEventType::META_DATA_FLUSH_COMPLETE;
    event.payload.set<EventPayload::Tag::meta>(meta);
    return event;
}

SensorInfo toInfo(const SensorDef& def) {
    SensorInfo info;
    info.sensorHandle = def.handle;
    info.name = def.name;
    info.vendor = def.vendor;
    info.version = 1;
    info.type = static_cast<SensorType>(def.type);
    info.typeAsString = def.typeAsString;
    info.maxRange = def.maxRange;
    info.resolution = def.resolution;
    info.power = def.powerMa;
    info.minDelayUs = def.minDelayUs;
    info.fifoReservedEventCount = 0;
    info.fifoMaxEventCount = 0;
    info.requiredPermission = "";
    info.maxDelayUs = def.maxDelayUs;
    info.flags = def.flags;
    return info;
}

ndk::ScopedAStatus illegal() { return ndk::ScopedAStatus::fromExceptionCode(EX_ILLEGAL_ARGUMENT); }

ndk::ScopedAStatus unsupported() { return ndk::ScopedAStatus::fromExceptionCode(EX_UNSUPPORTED_OPERATION); }

std::set<int32_t> wakeUpHandles(const std::vector<SensorDef>& defs) {
    std::set<int32_t> handles;
    for (const SensorDef& def : defs) {
        if (isWakeUp(def)) {
            handles.insert(def.handle);
        }
    }
    return handles;
}

// A bit of the wake lock queue's flag word the framework never sets, which tells the waiting
// thread to end.
constexpr uint32_t kStopWaiting = 1u << 31;

// Another such bit: wake-up events were written while the waiting thread slept without a
// deadline, so it takes the one they set.
constexpr uint32_t kLookAgain = 1u << 30;

}  // namespace

Sensors::Sensors(std::vector<SensorDef> sensors, Sender send)
    : mDefs(std::move(sensors)), mSend(std::move(send)), mWakeUpHandles(wakeUpHandles(mDefs)), mActivations(mDefs) {}

Sensors::~Sensors() {
    stopWaiting();
    std::lock_guard<std::mutex> lock(mMutex);
    unmapLocked();
}

void Sensors::stopWaiting() {
    if (mWaiter.joinable()) {
        mWaiting->wake(kStopWaiting);
        mWaiter.join();
    }
    mWaiting = nullptr;
}

void Sensors::waitForHandled(WakeLockQueue* queue) {
    const uint32_t written = static_cast<uint32_t>(ISensors::WAKE_LOCK_QUEUE_FLAG_BITS_DATA_WRITTEN);
    for (;;) {
        // While wake-up events wait, the sleep ends at the interface's timeout; otherwise it
        // has no end but the framework's answer, the HAL's own call to look again (new
        // events), or the stop.
        std::optional<int64_t> deadline;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            deadline = mWakeUps.deadline();
        }
        const uint32_t bits = queue->wait(written | kLookAgain | kStopWaiting, deadline);
        if ((bits & kStopWaiting) != 0) {
            return;
        }
        std::lock_guard<std::mutex> lock(mMutex);
        if ((bits & written) != 0 && mWakeUps.handled(queue->take())) {
            mWakeLock.release();
        }
        if (mWakeUps.expire(monotonicNowNs())) {
            SENSORS_LOGW("the framework did not say it handled wake-up events within a second; the wake lock is "
                         "let go");
            mWakeLock.release();
        }
    }
}

void Sensors::ask(const Request& request) {
    if (!mSend(encodeActivate(request.kind, request.enabled, request.intervalUs))) {
        SENSORS_LOGW("the host is not connected; it is asked again when it connects");
    }
}

void Sensors::hostConnected() {
    std::vector<Request> on;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        on = mActivations.active();
    }
    for (const Request& request : on) {
        ask(request);
    }
}

void Sensors::onReadings(const std::vector<Reading>& readings) {
    std::lock_guard<std::mutex> lock(mMutex);
    std::vector<Event> events;
    for (const PlainEvent& plain : mClock.stamp(readings, bootTimeNs())) {
        // A reading still on its way when the sensor was turned off is not the framework's.
        if (mActivations.enabled(plain.handle)) {
            events.push_back(toEvent(plain));
        }
    }
    writeLocked(events);
}

void Sensors::writeLocked(const std::vector<Event>& events) {
    if (events.empty() || !mQueue) {
        return;
    }
    // Wake-up events are counted only where the framework says when it has handled them.
    auto isWakeUpEvent = [this](const Event& event) {
        return event.sensorType != SensorType::META_DATA && mWakeUpHandles.count(event.sensorHandle) != 0;
    };
    const bool tracked = mWakeLockQueue != nullptr;
    const bool wakeUps = tracked && std::any_of(events.begin(), events.end(), isWakeUpEvent);
    if (wakeUps) {
        // Held before the events are visible, so the system cannot suspend between the write
        // and the framework's read.
        mWakeLock.acquire();
    }
    const size_t written = mQueue->write(events.data(), events.size());
    if (written < events.size()) {
        SENSORS_LOGW("the framework's event queue is full; dropped %zu events", events.size() - written);
    }
    if (wakeUps) {
        const auto end = events.begin() + static_cast<std::ptrdiff_t>(written);
        const bool hadDeadline = mWakeUps.deadline().has_value();
        mWakeUps.written(static_cast<uint64_t>(std::count_if(events.begin(), end, isWakeUpEvent)),
                         monotonicNowNs());
        if (mWakeUps.pending() == 0) {
            mWakeLock.release();
        } else if (!hadDeadline) {
            // The waiting thread sleeps with no deadline; it takes this one. One that already
            // has a deadline finds the later one when it wakes.
            mWakeLockQueue->wake(kLookAgain);
        }
    }
    if (written > 0) {
        mQueue->wake(static_cast<uint32_t>(ISensors::EVENT_QUEUE_FLAG_BITS_READ_AND_PROCESS));
    }
}

ndk::ScopedAStatus Sensors::activate(int32_t sensorHandle, bool enabled) {
    std::optional<Request> request;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        request = mActivations.activate(sensorHandle, enabled);
    }
    if (!request) {
        return illegal();
    }
    ask(*request);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Sensors::batch(int32_t sensorHandle, int64_t samplingPeriodNs, int64_t /*maxReportLatencyNs*/) {
    std::optional<Request> request;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        if (!mActivations.has(sensorHandle) || samplingPeriodNs < 0) {
            return illegal();
        }
        request = mActivations.batch(sensorHandle, samplingPeriodNs);
    }
    // The host sends each reading as it arrives; nothing is held back for later.
    if (request) {
        ask(*request);
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Sensors::configDirectReport(int32_t, int32_t, ISensors::RateLevel, int32_t* result) {
    *result = ISensors::ERROR_BAD_VALUE;
    return unsupported();
}

ndk::ScopedAStatus Sensors::flush(int32_t sensorHandle) {
    std::lock_guard<std::mutex> lock(mMutex);
    if (!mActivations.has(sensorHandle)) {
        return illegal();
    }
    // Nothing is batched, so every event is already in the queue.
    writeLocked({flushComplete(sensorHandle)});
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Sensors::getSensorsList(std::vector<SensorInfo>* result) {
    result->clear();
    for (const SensorDef& def : mDefs) {
        result->push_back(toInfo(def));
    }
    return ndk::ScopedAStatus::ok();
}

void Sensors::unmapLocked() {
    mQueue.reset();
    mWakeLockQueue.reset();
    for (const Mapping& mapping : mMappings) {
        munmap(mapping.base, mapping.length);
    }
    mMappings.clear();
}

ndk::ScopedAStatus Sensors::initialize(const EventDescriptor& eventQueueDescriptor,
                                       const WakeLockDescriptor& wakeLockDescriptor,
                                       const std::shared_ptr<SensorsCallback>& sensorsCallback) {
    // The framework starts (again): what waited for the old one goes with it.
    stopWaiting();
    std::vector<Request> off;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        unmapLocked();
        mWakeUps.reset();
        mWakeLock.release();
        // The framework starts (again) with every sensor off.
        off = mActivations.clear();
        mCallback = sensorsCallback;

        const EventDescriptor& desc = eventQueueDescriptor;
        if (desc.quantum != static_cast<int32_t>(sizeof(Event)) || desc.grantors.size() <= kRing) {
            SENSORS_LOGE("the framework's event queue has events of %d bytes and %zu parts; this HAL writes "
                         "events of %zu bytes into a queue of at least 3",
                         desc.quantum, desc.grantors.size(), sizeof(Event));
            return illegal();
        }
        const long page = sysconf(_SC_PAGESIZE);
        auto mapIn = [&](const auto& queue, size_t index) -> uint8_t* {
            if (index >= queue.grantors.size()) {
                return nullptr;
            }
            const auto& grantor = queue.grantors[index];
            if (grantor.fdIndex < 0 || static_cast<size_t>(grantor.fdIndex) >= queue.handle.fds.size() ||
                grantor.offset < 0 || grantor.extent <= 0 || page <= 0) {
                return nullptr;
            }
            const int fd = queue.handle.fds[static_cast<size_t>(grantor.fdIndex)].get();
            const off_t mapOffset = static_cast<off_t>((grantor.offset / page) * page);
            const size_t length = static_cast<size_t>(grantor.offset - mapOffset + grantor.extent);
            void* base = mmap(nullptr, length, PROT_READ | PROT_WRITE, MAP_SHARED, fd, mapOffset);
            if (base == MAP_FAILED) {
                return nullptr;
            }
            mMappings.push_back(Mapping{base, length});
            return static_cast<uint8_t*>(base) + (grantor.offset - mapOffset);
        };
        auto map = [&](size_t index) { return mapIn(desc, index); };
        uint8_t* read = map(kReadCounter);
        uint8_t* write = map(kWriteCounter);
        uint8_t* ring = map(kRing);
        uint8_t* flag = map(kFlagWord);
        if (read == nullptr || write == nullptr || ring == nullptr) {
            SENSORS_LOGE("cannot map the framework's event queue");
            unmapLocked();
            return illegal();
        }
        mQueue = std::make_unique<EventQueue>(
            reinterpret_cast<std::atomic<uint64_t>*>(read), reinterpret_cast<std::atomic<uint64_t>*>(write), ring,
            static_cast<size_t>(desc.grantors[kRing].extent), sizeof(Event),
            reinterpret_cast<std::atomic<uint32_t>*>(flag));
        SENSORS_LOGI("the framework's event queue holds %zu events", mQueue->capacityItems());

        // The wake lock queue matters only to a HAL with a wake-up sensor; without one,
        // nothing is mapped for it and no thread waits on it.
        const WakeLockDescriptor& wake = wakeLockDescriptor;
        if (!mWakeUpHandles.empty() && wake.quantum == static_cast<int32_t>(sizeof(int32_t))) {
            uint8_t* wakeRead = mapIn(wake, kReadCounter);
            uint8_t* wakeWrite = mapIn(wake, kWriteCounter);
            uint8_t* wakeRing = mapIn(wake, kRing);
            uint8_t* wakeFlag = mapIn(wake, kFlagWord);
            if (wakeRead != nullptr && wakeWrite != nullptr && wakeRing != nullptr && wakeFlag != nullptr) {
                mWakeLockQueue = std::make_unique<WakeLockQueue>(
                    reinterpret_cast<std::atomic<uint64_t>*>(wakeRead),
                    reinterpret_cast<std::atomic<uint64_t>*>(wakeWrite), wakeRing,
                    static_cast<size_t>(wake.grantors[kRing].extent), reinterpret_cast<std::atomic<uint32_t>*>(wakeFlag));
            } else {
                SENSORS_LOGW("cannot map the framework's wake lock queue; wake-up events go without a wake lock");
            }
        }
        if (mWakeLockQueue) {
            mWaiting = mWakeLockQueue.get();
            mWaiter = std::thread([this, queue = mWaiting] { waitForHandled(queue); });
        }
    }
    for (const Request& request : off) {
        ask(request);
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Sensors::injectSensorData(const Event&) { return unsupported(); }

ndk::ScopedAStatus Sensors::registerDirectChannel(const ISensors::SharedMemInfo&, int32_t* result) {
    *result = ISensors::ERROR_BAD_VALUE;
    return unsupported();
}

ndk::ScopedAStatus Sensors::setOperationMode(ISensors::OperationMode mode) {
    return mode == ISensors::OperationMode::NORMAL ? ndk::ScopedAStatus::ok() : unsupported();
}

ndk::ScopedAStatus Sensors::unregisterDirectChannel(int32_t) { return unsupported(); }

}  // namespace dsa::sensors
