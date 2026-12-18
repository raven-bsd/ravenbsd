/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include "../../../crates/raven-module/include/raven_module.h"

static volatile uint64_t initialized = 0x726176656e;
static volatile uint64_t uninitialized;

int32_t
raven_module_init(const struct raven_module_api_v1 *api)
{
	if (api->version != RAVEN_MODULE_ABI_V1 || api->size != sizeof(*api))
		return 1;
	if (initialized != 0x726176656e || uninitialized != 0)
		return 2;
	uninitialized = initialized + 1;
	return 0;
}

int32_t
raven_module_fini(void)
{
	return uninitialized != 0x726176656f;
}
