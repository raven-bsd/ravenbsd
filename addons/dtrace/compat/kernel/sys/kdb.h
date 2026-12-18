/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_KDB_H
#define RAVEN_DTRACE_SYS_KDB_H

#define KDB_WHY_DTRACE "dtrace"

void kdb_enter(const char *, const char *);

#endif
