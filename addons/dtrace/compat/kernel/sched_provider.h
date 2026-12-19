/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SCHED_PROVIDER_H
#define RAVEN_DTRACE_SCHED_PROVIDER_H

struct raven_module_api_v1;

int raven_dtrace_sched_bind(const struct raven_module_api_v1 *);
int raven_dtrace_sched_attach(void);
int raven_dtrace_sched_detach(void);

#endif
