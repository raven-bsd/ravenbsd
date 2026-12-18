/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_CALLOUT_H
#define RAVEN_DTRACE_SYS_CALLOUT_H

#include <raven_module.h>

struct callout {
	struct raven_module_callout native;
};

int raven_dtrace_callout_bind(const struct raven_module_api_v1 *);
uint32_t raven_dtrace_callout_hz(void);
void callout_init(struct callout *, int);
int callout_reset(struct callout *, int, raven_module_callout_fn *, void *);
void callout_drain(struct callout *);

#endif
