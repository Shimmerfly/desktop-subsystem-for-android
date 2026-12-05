// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Asks the host something on its device port until it answers, trying again only when the
// host says it listens on a device port again: never on a timer.

#pragma once

#include <functional>
#include <optional>

#include "port_news.h"

namespace dsa::device_ports {

// Calls `ask` until it gives an answer, and returns it. After each miss it waits for `news`
// of the host listening on a device port again; `missed` is called on the first miss only.
// Nothing once `stopping` holds after a wake().
template <typename Answer>
std::optional<Answer> askUntilAnswered(PortNews& news, const std::function<bool()>& stopping,
                                       const std::function<std::optional<Answer>()>& ask,
                                       const std::function<void()>& missed) {
    bool told = false;
    while (!stopping()) {
        // Read before asking, so word that comes while it asks still ends the wait after it.
        const uint32_t seen = news.count();
        std::optional<Answer> answer = ask();
        if (answer) {
            return answer;
        }
        if (!told) {
            missed();
            told = true;
        }
        if (!news.waitPast(seen, stopping)) {
            break;
        }
    }
    return std::nullopt;
}

}  // namespace dsa::device_ports
