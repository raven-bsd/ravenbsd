/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_CLOCK_H
#define RAVEN_DTRACE_CLOCK_H

#include <stdint.h>

int64_t dtrace_gethrtime(void);
int64_t dtrace_gethrestime(void);

#endif
