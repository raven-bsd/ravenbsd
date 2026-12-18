/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_PROBE_KERNEL_H
#define RAVEN_DTRACE_PROBE_KERNEL_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

bool raven_dtrace_probe_memory_supported(void);
bool raven_dtrace_kernel_range(uintptr_t, size_t);
int raven_dtrace_kernel_read(uintptr_t, void *, size_t);

#endif
