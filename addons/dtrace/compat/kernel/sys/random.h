/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_RANDOM_H
#define RAVEN_DTRACE_SYS_RANDOM_H

#include <raven_module.h>

int raven_dtrace_random_bind(const struct raven_module_api_v1 *);
int raven_dtrace_random_seed(uint64_t state[2]);

#endif
