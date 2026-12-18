/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_STAT_H
#define RAVEN_DTRACE_SYS_STAT_H

#include_next <sys/stat.h>

/* The Solaris names designate the same large-file ABI used by Raven. */
#define stat64 stat
#define fstat64 fstat
#define lstat64 lstat

#endif
