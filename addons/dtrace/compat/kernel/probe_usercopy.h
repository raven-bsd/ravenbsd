/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_PROBE_USERCOPY_H
#define RAVEN_DTRACE_PROBE_USERCOPY_H

#include <stddef.h>
#include <stdint.h>

void dtrace_copyin(uintptr_t, uintptr_t, size_t, volatile uint16_t *);
void dtrace_copyinstr(uintptr_t, uintptr_t, size_t, volatile uint16_t *);
void dtrace_copyout(uintptr_t, uintptr_t, size_t, volatile uint16_t *);
void dtrace_copyoutstr(uintptr_t, uintptr_t, size_t, volatile uint16_t *);
uint8_t dtrace_fuword8(void *);
uint16_t dtrace_fuword16(void *);
uint32_t dtrace_fuword32(void *);
uint64_t dtrace_fuword64(void *);

#endif
