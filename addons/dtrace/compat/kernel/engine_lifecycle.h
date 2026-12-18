/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_ENGINE_LIFECYCLE_H
#define RAVEN_DTRACE_ENGINE_LIFECYCLE_H

struct raven_module_api_v1;

/* The authenticated loader serializes these operations. A successful stop
 * has quiesced every user of the adapter state before it returns. */
int raven_dtrace_activate(const struct raven_module_api_v1 *, int (*start)(void));
int raven_dtrace_deactivate(int (*stop)(void));

#endif
