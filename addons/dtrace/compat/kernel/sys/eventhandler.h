/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_EVENTHANDLER_H
#define RAVEN_DTRACE_SYS_EVENTHANDLER_H

#include <sys/linker.h>

int raven_dtrace_event_bind(const struct raven_module_api_v1 *);
int raven_dtrace_event_watch(raven_module_loaded_fn *, raven_module_unload_try_fn *);
void raven_dtrace_event_unwatch(void);

#endif
