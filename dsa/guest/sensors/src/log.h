// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Logging for the sensors HAL (dsa-sensors).

#pragma once

#ifdef __ANDROID__
#include <android/log.h>

#define SENSORS_LOGE(...) __android_log_print(ANDROID_LOG_ERROR, "dsa-sensors", __VA_ARGS__)
#define SENSORS_LOGW(...) __android_log_print(ANDROID_LOG_WARN, "dsa-sensors", __VA_ARGS__)
#define SENSORS_LOGI(...) __android_log_print(ANDROID_LOG_INFO, "dsa-sensors", __VA_ARGS__)
#else
// Off Android (the tests), to standard error.
#include <cstdio>

#define SENSORS_LOGE(...) (std::fprintf(stderr, __VA_ARGS__), std::fputc('\n', stderr))
#define SENSORS_LOGW(...) SENSORS_LOGE(__VA_ARGS__)
#define SENSORS_LOGI(...) SENSORS_LOGE(__VA_ARGS__)
#endif
