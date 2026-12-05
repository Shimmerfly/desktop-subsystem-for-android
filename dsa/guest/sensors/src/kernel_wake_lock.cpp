// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include <fcntl.h>
#include <unistd.h>

#include <cerrno>
#include <cstring>

#include "log.h"
#include "wake_lock.h"

namespace dsa::sensors {

bool KernelWakeLock::writeTo(const char* path) {
    const int fd = open(path, O_WRONLY | O_CLOEXEC);
    if (fd < 0) {
        if (!mWarned) {
            SENSORS_LOGW("cannot open %s (%s); wake-up events go without a wake lock", path, strerror(errno));
            mWarned = true;
        }
        return false;
    }
    const ssize_t written = write(fd, mName.data(), mName.size());
    close(fd);
    return written == static_cast<ssize_t>(mName.size());
}

void KernelWakeLock::acquire() {
    if (!mHeld) {
        mHeld = writeTo("/sys/power/wake_lock");
    }
}

void KernelWakeLock::release() {
    if (mHeld) {
        writeTo("/sys/power/wake_unlock");
        mHeld = false;
    }
}

}  // namespace dsa::sensors
