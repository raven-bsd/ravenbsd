/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_USER_STACK_H
#define RAVEN_DTRACE_USER_STACK_H

#include <stdint.h>

void dtrace_getupcstack(uint64_t *, int);
void dtrace_getufpstack(uint64_t *, uint64_t *, int);
int dtrace_getustackdepth(void);

#endif
