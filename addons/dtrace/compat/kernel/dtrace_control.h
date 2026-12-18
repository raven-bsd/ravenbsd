/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_CONTROL_H
#define RAVEN_DTRACE_CONTROL_H

struct raven_module_api_v1;
int raven_dtrace_control_bind(const struct raven_module_api_v1 *);
int raven_dtrace_control_publish(void);
int raven_dtrace_control_unpublish(void);

#endif
