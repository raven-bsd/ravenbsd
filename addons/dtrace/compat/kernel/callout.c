/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/callout.h>
#include "clock.h"

static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_callout_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, callout_drain) +
	    sizeof(api->callout_drain) || api->timer_hz == 0)
		return ENOTSUP;
	int error = api->callout_prepare();
	if (error == 0)
		kernel_api = api;
	return error;
}

uint32_t
raven_dtrace_callout_hz(void)
{
	return kernel_api->timer_hz;
}

int64_t
dtrace_gethrtime(void)
{
	return (int64_t)kernel_api->monotonic_ns();
}

int64_t
dtrace_gethrestime(void)
{
	return (int64_t)kernel_api->realtime_ns();
}

void
callout_init(struct callout *callout, int mpsafe)
{
	/* The original DTrace callouts are MPSAFE and need no associated lock. */
	(void)mpsafe;
	kernel_api->callout_init(&callout->native);
}

int
callout_reset(struct callout *callout, int ticks,
    raven_module_callout_fn *function, void *argument)
{
	return kernel_api->callout_reset(&callout->native, ticks, function, argument);
}

void
callout_drain(struct callout *callout)
{
	kernel_api->callout_drain(&callout->native);
}
