/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_CLOCK_H
#define RAVEN_DTRACE_CLOCK_H

#include <stdint.h>

#define NANOSEC UINT64_C(1000000000)
#define MSEC2NSEC(milliseconds) ((int64_t)(milliseconds) * INT64_C(1000000))

uint64_t dtrace_gethrtime(void);
uint64_t dtrace_gethrestime(void);

#endif
