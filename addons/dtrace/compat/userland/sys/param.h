/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_PARAM_H
#define RAVEN_DTRACE_SYS_PARAM_H

#include_next <sys/param.h>
#include <stdint.h>

#ifndef ALIGNED_POINTER
#define ALIGNED_POINTER(pointer, type) (((uintptr_t)(pointer) & (sizeof(type) - 1)) == 0)
#endif

/* Both interfaces require a power-of-two alignment. */
#ifndef roundup2
#define roundup2(value, align) (((value) + ((align) - 1)) & ~((align) - 1))
#endif
#ifndef P2ROUNDUP
#define P2ROUNDUP(value, align) roundup2(value, align)
#endif
#ifndef ABS
#define ABS(value) ((value) < 0 ? -(value) : (value))
#endif

#endif
