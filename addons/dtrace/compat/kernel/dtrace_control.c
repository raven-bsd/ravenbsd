/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/conf.h>
#include <sys/cred.h>
#include <sys/kmem.h>
#include <sys/proc.h>
#include "dtrace_control.h"

extern struct raven_dtrace_devices dtrace_devices __attribute__((visibility("hidden")));
static const struct raven_module_api_v1 *kernel_api;

struct open_device {
	struct cdev device;
	cred_t owner;
};

static int
control_open(uint32_t endpoint, void **out)
{
	cred_t caller;
	if (!raven_dtrace_cred_is_root(raven_dtrace_cred_current(&caller)))
		return EACCES;
	struct open_device *open = kmem_zalloc(sizeof(*open), KM_NOSLEEP);
	if (open == NULL)
		return ENOMEM;
	open->owner = caller;
	int error = raven_cdev_open(&dtrace_devices, endpoint, &open->device,
	    &open->owner, 0, raven_dtrace_current_thread());
	if (error != 0) {
		kmem_free(open, sizeof(*open));
		return error;
	}
	*out = open;
	return 0;
}

static int
control_ioctl(void *data, uint32_t command, void *buffer, size_t size)
{
	struct open_device *open = data;
	cred_t caller;
	return raven_cdev_ioctl(&open->device, raven_dtrace_cred_current(&caller),
	    command, buffer, size, raven_dtrace_current_thread());
}

static void
control_close(void *data)
{
	struct open_device *open = data;
	raven_cdev_close(&open->device);
	kmem_free(open, sizeof(*open));
}

int
raven_dtrace_control_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, dtrace_device) +
	    sizeof(api->dtrace_device) || api->dtrace_device == NULL)
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

int
raven_dtrace_control_publish(void)
{
	return kernel_api->dtrace_device(control_open, control_ioctl, control_close);
}

int
raven_dtrace_control_unpublish(void)
{
	return kernel_api->dtrace_device(NULL, NULL, NULL);
}
