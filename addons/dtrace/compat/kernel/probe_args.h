/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_PROBE_ARGS_H
#define RAVEN_DTRACE_PROBE_ARGS_H

#include <stdint.h>

struct dtrace_state;
uint64_t dtrace_getarg(int, int);
void dtrace_probe_error(struct dtrace_state *, uint32_t, int, int, int, uintptr_t);

#endif
