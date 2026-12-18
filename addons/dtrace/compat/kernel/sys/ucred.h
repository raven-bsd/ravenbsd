/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_UCRED_H
#define RAVEN_DTRACE_SYS_UCRED_H

/* The kernel-facing snapshot has a different layout from libc's
 * getpeerucred() result. Both donor includes must see the same tag. */
#include <sys/cred.h>

#endif
