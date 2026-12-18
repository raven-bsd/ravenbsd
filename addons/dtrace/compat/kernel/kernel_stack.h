/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_KERNEL_STACK_H
#define RAVEN_DTRACE_KERNEL_STACK_H

#include <stddef.h>
#include <stdint.h>

uintptr_t dtrace_caller(int);
int dtrace_getstackdepth(int);
void dtrace_getpcstack(uintptr_t *, int, int, uint32_t *);
size_t raven_dtrace_kernel_stack(uintptr_t, size_t, uintptr_t *, size_t);
int raven_dtrace_kernel_stack_word(uintptr_t, uint64_t *);

#endif
