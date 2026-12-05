// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "list_follower.h"

#include <sys/socket.h>
#include <unistd.h>

#include <algorithm>
#include <cerrno>
#include <utility>
#include <variant>

namespace dsa::camera {

namespace {

// The largest frame the host may send: a 4096 by 2304 picture with its framing, and room.
constexpr uint32_t kMaxHostFrame = 16 * 1024 * 1024;

// The wait before connecting again after the host's camera port could not be reached, doubled
// after each failure up to the longest. A vsock port that starts listening tells nobody, so
// this is the one wait here; it runs only while the host's window manager, which serves the
// port, is not there, and never while the connection is open.
constexpr std::chrono::milliseconds kFirstRetry{250};
constexpr std::chrono::milliseconds kLongestRetry{8000};

bool readAll(int fd, uint8_t* out, size_t size) {
    size_t done = 0;
    while (done < size) {
        const ssize_t n = recv(fd, out + done, size - done, 0);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return false;
        done += static_cast<size_t>(n);
    }
    return true;
}

}  // namespace

bool readFramed(int fd, std::vector<uint8_t>* frame) {
    uint8_t header[4];
    if (!readAll(fd, header, sizeof(header))) return false;
    const uint32_t size = static_cast<uint32_t>(header[0]) | (static_cast<uint32_t>(header[1]) << 8) |
                          (static_cast<uint32_t>(header[2]) << 16) | (static_cast<uint32_t>(header[3]) << 24);
    if (size > kMaxHostFrame) return false;
    frame->resize(size);
    return readAll(fd, frame->data(), size);
}

CameraListFollower::CameraListFollower(Connect connect, OnList onList, OnFailure onFailure)
    : mConnect(std::move(connect)), mOnList(std::move(onList)), mOnFailure(std::move(onFailure)) {}

CameraListFollower::~CameraListFollower() { stop(); }

void CameraListFollower::start() {
    mThread = std::thread([this] { run(); });
    std::unique_lock<std::mutex> lock(mLock);
    mChanged.wait(lock, [this] { return mFirstDone || mStopped; });
}

void CameraListFollower::stop() {
    {
        std::lock_guard<std::mutex> lock(mLock);
        mStopped = true;
        if (mFd >= 0) {
            // Ends the read the thread waits in.
            shutdown(mFd, SHUT_RDWR);
        }
    }
    mChanged.notify_all();
    if (mThread.joinable() && mThread.get_id() != std::this_thread::get_id()) {
        mThread.join();
    }
}

uint32_t CameraListFollower::connections() const {
    std::lock_guard<std::mutex> lock(mLock);
    return mConnections;
}

void CameraListFollower::firstDone() {
    {
        std::lock_guard<std::mutex> lock(mLock);
        mFirstDone = true;
    }
    mChanged.notify_all();
}

void CameraListFollower::run() {
    std::chrono::milliseconds retry = kFirstRetry;
    bool failing = false;
    while (true) {
        {
            std::lock_guard<std::mutex> lock(mLock);
            if (mStopped) break;
        }
        std::string error;
        const int fd = mConnect(&error);
        if (fd >= 0) {
            {
                std::lock_guard<std::mutex> lock(mLock);
                ++mConnections;
                if (mStopped) {
                    ::close(fd);
                    break;
                }
                mFd = fd;
            }
            failing = false;
            retry = kFirstRetry;
            follow(fd);
            {
                std::lock_guard<std::mutex> lock(mLock);
                mFd = -1;
            }
            ::close(fd);
            // The host went away: its cameras with it.
            mOnList({});
        } else if (!failing) {
            failing = true;
            mOnFailure(error);
        }
        firstDone();
        std::unique_lock<std::mutex> lock(mLock);
        if (mChanged.wait_for(lock, retry, [this] { return mStopped; })) break;
        retry = std::min(retry * 2, kLongestRetry);
    }
    firstDone();
}

void CameraListFollower::follow(int fd) {
    std::vector<uint8_t> frame;
    // The host sends a list now and on each change; it sends nothing else on a connection that
    // opens no camera. The read waits as long as that takes.
    while (readFramed(fd, &frame)) {
        HostMessage message = decodeHostFrame(frame.data(), frame.size());
        if (auto* list = std::get_if<CameraList>(&message)) {
            mOnList(std::move(list->cameras));
            firstDone();
        }
    }
}

}  // namespace dsa::camera
