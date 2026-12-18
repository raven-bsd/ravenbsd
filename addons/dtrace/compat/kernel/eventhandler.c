/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/eventhandler.h>

static const struct raven_module_api_v1 *kernel_api;
static char observer_cookie;

int
raven_dtrace_event_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, module_unwatch) +
	    sizeof(api->module_unwatch))
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

int
raven_dtrace_event_watch(raven_module_loaded_fn *loaded, raven_module_unload_try_fn *unload_try)
{
	if (loaded == NULL || unload_try == NULL)
		return EINVAL;
	return kernel_api->module_watch(&observer_cookie, loaded, unload_try);
}

void
raven_dtrace_event_unwatch(void)
{
	kernel_api->module_unwatch(&observer_cookie);
}
