/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SOLARIS_TYPES_H
#define RAVEN_DTRACE_SOLARIS_TYPES_H

#include <stdint.h>
#include <string.h>
#include <sys/types.h>

typedef unsigned char uchar_t;
typedef unsigned short ushort_t;
typedef unsigned long ulong_t;
typedef long long longlong_t;
typedef unsigned long long u_longlong_t;
typedef int64_t hrtime_t;
typedef enum { B_FALSE, B_TRUE } boolean_t;

#endif
