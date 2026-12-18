/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/systm.h>

static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_bind_usercopy(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, copy_to_user) +
	    sizeof(api->copy_to_user))
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

int
copyin(const void *user, void *kernel, size_t size)
{
	if (kernel_api == NULL)
		return ENXIO;
	return kernel_api->copy_from_user(user, kernel, size);
}

int
copyout(const void *kernel, void *user, size_t size)
{
	if (kernel_api == NULL)
		return ENXIO;
	return kernel_api->copy_to_user(kernel, user, size);
}
