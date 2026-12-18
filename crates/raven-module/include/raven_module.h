/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_MODULE_H
#define RAVEN_MODULE_H

#include <stdint.h>

#define RAVEN_MODULE_ABI_V1 1

struct raven_module_api_v1 {
	uint32_t version;
	uint32_t size;
};

/* A nonzero init result refuses the module. Init must undo its side effects on failure. */
int32_t raven_module_init(const struct raven_module_api_v1 *);

/* A nonzero fini result leaves the module loaded. */
int32_t raven_module_fini(void);

#endif
