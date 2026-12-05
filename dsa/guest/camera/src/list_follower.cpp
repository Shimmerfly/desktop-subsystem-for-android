// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "list_follower.h"

#include <sys/socket.h>
#include <unistd.h>

#include <cerrno>
#include <utility>
#include <variant>

namespace dsa::camera {

namespace {

// The largest frame the host may send: a 4096 by 2304 picture with its framing, and room.
constexpr uint32_t kMaxHostFrame = 16 * 1024 * 1024;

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

CameraListFollower::CameraListFollower(Connect connect, OnList onList, OnFailure onFailure,
                                       device_ports::PortNews& news)
    : mConnect(std::move(connect)), mOnList(std::move(onList)), mOnFailure(std::move(onFailure)), mNews(news) {}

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
    mNews.wake();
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
    bool failing = false;
    // Whether the last connection brought a list before it ended: then the host may have
    // closed just that one, and it is tried again at once.
    bool lostWorking = false;
    while (!mStopped) {
        // Read before the try, so word that comes while it tries still ends the wait after it.
        const uint32_t seen = mNews.count();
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
            lostWorking = follow(fd);
            {
                std::lock_guard<std::mutex> lock(mLock);
                mFd = -1;
            }
            ::close(fd);
            // The host went away: its cameras with it.
            mOnList({});
            firstDone();
            if (lostWorking) {
                continue;
            }
        } else if (!failing) {
            failing = true;
            mOnFailure(error);
        }
        firstDone();
        // Nobody serves the port now. The host says when it listens there again; until then
        // nothing here wakes.
        if (!mNews.waitPast(seen, [this] { return mStopped.load(); })) break;
    }
    firstDone();
}

bool CameraListFollower::follow(int fd) {
    bool listed = false;
    std::vector<uint8_t> frame;
    // The host sends a list now and on each change; it sends nothing else on a connection that
    // opens no camera. The read waits as long as that takes.
    while (readFramed(fd, &frame)) {
        HostMessage message = decodeHostFrame(frame.data(), frame.size());
        if (auto* list = std::get_if<CameraList>(&message)) {
            mOnList(std::move(list->cameras));
            listed = true;
            firstDone();
        }
    }
    return listed;
}

}  // namespace dsa::camera
