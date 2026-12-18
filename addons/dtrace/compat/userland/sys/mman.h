/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_MMAN_H
#define RAVEN_DTRACE_SYS_MMAN_H

#include_next <sys/mman.h>

/* Raven's native file offsets are already 64 bit. */
#define mmap64 mmap

#endif
