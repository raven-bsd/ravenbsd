/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include "../../../crates/raven-module/include/raven_module.h"

static volatile uint64_t initialized = 0x726176656e;
static volatile uint64_t uninitialized;
static const struct raven_module_api_v1 *kernel;
static uint64_t *scratch;

int32_t
raven_module_init(const struct raven_module_api_v1 *api)
{
	if (api->version != RAVEN_MODULE_ABI_V1 || api->size < sizeof(*api))
		return 1;
	uint64_t start = api->monotonic_ns();
	uint64_t elapsed = 0;
	if (start == 0)
		return 6;
	for (unsigned i = 0; i < 1000000; i++) {
		uint64_t now = api->monotonic_ns();
		if (now < start)
			return 7;
		elapsed = now - start;
		if (elapsed >= 100000)
			break;
	}
	if (elapsed < 100000)
		return 8;
	if (initialized != 0x726176656e || uninitialized != 0)
		return 2;
	if (api->allocate(1, 24) != NULL)
		return 3;
	scratch = api->allocate(sizeof (*scratch), 64);
	if (scratch == NULL)
		return 4;
	if ((uintptr_t)scratch % 64 != 0 || *scratch != 0) {
		api->release(scratch, sizeof (*scratch), 64);
		return 5;
	}
	kernel = api;
	*scratch = initialized;
	uninitialized = initialized + 1;
	return 0;
}

int32_t
raven_module_fini(void)
{
	if (uninitialized != 0x726176656f || *scratch != initialized)
		return 1;
	kernel->release(scratch, sizeof (*scratch), 64);
	return 0;
}
