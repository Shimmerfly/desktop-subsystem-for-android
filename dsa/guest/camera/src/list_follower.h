// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The provider's one connection to the host's camera port that opens no camera. The host sends
// its camera list when the connection opens and again each time its cameras change (one
// plugged in or out, or the user's privacy setting changed), so the guest never asks: while
// the connection is open and nothing changes, nothing here wakes. While nobody serves the
// port, it waits for the host's word that it listens there again (device_ports), not a timer.

#pragma once

#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <functional>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "camera_messages.h"
#include "port_news.h"

namespace dsa::camera {

// Reads one length-prefixed frame (4 bytes little-endian, then the message) from `fd`. False
// when the connection ended or the frame is larger than any the host sends.
bool readFramed(int fd, std::vector<uint8_t>* frame);

class CameraListFollower {
   public:
    // Connects to the host's camera port and passes its handshake, leaving the host's first
    // list unread. Returns the socket, or -1 with why in `error`.
    using Connect = std::function<int(std::string* error)>;
    // Takes each list the host sends, and an empty list once the host went away.
    using OnList = std::function<void(std::vector<HostCamera>)>;
    // Takes a line on why the host cannot be followed, once for each run of failures.
    using OnFailure = std::function<void(const std::string& why)>;

    // `news` says when the host starts listening on a device port, which a follower with no
    // host waits for.
    CameraListFollower(Connect connect, OnList onList, OnFailure onFailure, device_ports::PortNews& news);
    ~CameraListFollower();

    // Connects and waits until the first list came or the first connection failed, so the
    // cameras present now are known when it returns; then follows them on a thread.
    void start();

    // Ends the connection and the thread.
    void stop();

    // How many times it connected to the host.
    uint32_t connections() const;

   private:
    void run();
    // Reads the host's lists on `fd` until the connection ends or `stop`. True when the host
    // sent at least one list on it.
    bool follow(int fd);
    void firstDone();

    Connect mConnect;
    OnList mOnList;
    OnFailure mOnFailure;
    device_ports::PortNews& mNews;
    mutable std::mutex mLock;
    std::condition_variable mChanged;
    std::atomic<bool> mStopped{false};
    bool mFirstDone = false;
    int mFd = -1;
    uint32_t mConnections = 0;
    std::thread mThread;
};

}  // namespace dsa::camera
