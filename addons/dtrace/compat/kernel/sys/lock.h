/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_LOCK_H
#define RAVEN_DTRACE_SYS_LOCK_H

#include <sys/mutex.h>

/* The caller may pass only a known, live Raven module mutex. A successful
 * query returns an opaque thread identity or NULL when unlocked. */
int raven_dtrace_lock_owner(const kmutex_t *, const void **);

#endif
