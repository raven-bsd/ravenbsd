/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_KERNEL_SYS_TYPES_H
#define RAVEN_DTRACE_KERNEL_SYS_TYPES_H

#include <stdint.h>

/* The standalone RNG object only needs integer types and builds without
 * a generated libc sysroot. */
#ifdef _KERNEL
#include <stdarg.h>
#include_next <sys/types.h>

typedef uintptr_t vm_offset_t;
typedef unsigned int zoneid_t;
typedef va_list __va_list;
#endif

#endif
