/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/cpuvar.h>
#include <sys/systm.h>
#include "probe_kernel.h"
#include "probe_usercopy.h"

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

static int
probe_copy(uintptr_t user, uintptr_t kernel, size_t size, bool write, bool string,
    volatile uint16_t *flags)
{
	uint64_t fault = user;
	if (kernel_api != NULL &&
	    kernel_api->size >= offsetof(struct raven_module_api_v1, probe_usercopy) +
	    sizeof(kernel_api->probe_usercopy) && kernel_api->probe_usercopy != NULL &&
	    kernel_api->probe_usercopy(user, (uint8_t *)kernel, size, write, string, &fault) == 0)
		return 1;
	*flags |= CPU_DTRACE_BADADDR;
	cpu_core[curcpu].cpuc_dtrace_illval = fault;
	return 0;
}

void
dtrace_copyin(uintptr_t user, uintptr_t kernel, size_t size, volatile uint16_t *flags)
{
	probe_copy(user, kernel, size, false, false, flags);
}

void
dtrace_copyinstr(uintptr_t user, uintptr_t kernel, size_t size, volatile uint16_t *flags)
{
	probe_copy(user, kernel, size, false, true, flags);
}

void
dtrace_copyout(uintptr_t kernel, uintptr_t user, size_t size, volatile uint16_t *flags)
{
	probe_copy(user, kernel, size, true, false, flags);
}

void
dtrace_copyoutstr(uintptr_t kernel, uintptr_t user, size_t size, volatile uint16_t *flags)
{
	probe_copy(user, kernel, size, true, true, flags);
}

static uint64_t
probe_word(const void *user, size_t size)
{
	uint64_t value = 0;
	volatile uint16_t *flags = &cpu_core[curcpu].cpuc_dtrace_flags;
	if (!probe_copy((uintptr_t)user, (uintptr_t)&value, size, false, false, flags))
		return 0;
	return value;
}

uint8_t
dtrace_fuword8(void *user)
{
	return (uint8_t)probe_word(user, sizeof(uint8_t));
}

uint16_t
dtrace_fuword16(void *user)
{
	return (uint16_t)probe_word(user, sizeof(uint16_t));
}

uint32_t
dtrace_fuword32(void *user)
{
	return (uint32_t)probe_word(user, sizeof(uint32_t));
}

uint64_t
dtrace_fuword64(void *user)
{
	return probe_word(user, sizeof(uint64_t));
}

bool
raven_dtrace_probe_memory_supported(void)
{
	return kernel_api != NULL &&
	    kernel_api->size >= offsetof(struct raven_module_api_v1, kernel_read) +
	    sizeof(kernel_api->kernel_read) && kernel_api->kernel_read != NULL &&
	    kernel_api->kernel_range != NULL && kernel_api->probe_usercopy != NULL;
}

bool
raven_dtrace_kernel_range(uintptr_t address, size_t size)
{
	return raven_dtrace_probe_memory_supported() &&
	    kernel_api->kernel_range(address, size);
}

int
raven_dtrace_kernel_read(uintptr_t address, void *target, size_t size)
{
	if (!raven_dtrace_probe_memory_supported())
		return ENOTSUP;
	return kernel_api->kernel_read(address, target, size);
}
