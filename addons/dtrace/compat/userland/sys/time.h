/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_TIME_H
#define RAVEN_DTRACE_SYS_TIME_H

#include_next <sys/time.h>
#include <stdint.h>
#include <time.h>

#define SEC 1
#define MILLISEC 1000
#define MICROSEC 1000000
#define NANOSEC INT64_C(1000000000)

static inline int64_t
gethrtime(void)
{
	struct timespec now;
	if (clock_gettime(CLOCK_MONOTONIC, &now) != 0)
		return 0;
	if (now.tv_sec > (INT64_MAX - now.tv_nsec) / NANOSEC)
		return INT64_MAX;
	return now.tv_sec * NANOSEC + now.tv_nsec;
}

#endif
