/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/random.h>

static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_random_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, random_seed) +
	    sizeof(api->random_seed))
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

int
raven_dtrace_random_seed(uint64_t state[2])
{
	uint64_t seed[2];
	int error = kernel_api->random_seed((uint8_t *)seed);
	if (error != 0)
		return error;
	/* The original xoroshiro128+ generator cannot leave the zero state. */
	if ((seed[0] | seed[1]) == 0)
		return EAGAIN;
	state[0] = seed[0];
	state[1] = seed[1];
	return 0;
}
