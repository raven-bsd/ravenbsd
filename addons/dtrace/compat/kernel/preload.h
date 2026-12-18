/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_PRELOAD_H
#define RAVEN_DTRACE_PRELOAD_H

#include <raven_module.h>

/* Validated ASCII hex in the immutable boot archive. bytes is the decoded size. */
struct raven_dtrace_hex {
	const uint8_t *digits;
	size_t bytes;
};

int raven_dtrace_preload_bind(const struct raven_module_api_v1 *);
int raven_dtrace_dof_hex(const char *, struct raven_dtrace_hex *);
int raven_dtrace_hex_decode(const struct raven_dtrace_hex *, void *, size_t);

#endif
