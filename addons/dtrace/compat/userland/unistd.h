/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_UNISTD_H
#define RAVEN_DTRACE_UNISTD_H

#include_next <unistd.h>

/* POSIX fork copies only the calling thread, as Solaris fork1 does. */
#define fork1 fork

#endif
