/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/cpuvar.h>

cpu_core_t cpu_core[MAXCPU];
solaris_cpu_t solaris_cpu[MAXCPU];
kmutex_t cpu_lock;
static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_cpu_init(const struct raven_module_api_v1 *api)
{
	if (kernel_api != NULL)
		return EBUSY;
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, mutex_owned) +
	    sizeof(api->mutex_owned) || api->cpu_capacity != MAXCPU)
		return ENOTSUP;

	__builtin_memset(cpu_core, 0, sizeof(cpu_core));
	__builtin_memset(solaris_cpu, 0, sizeof(solaris_cpu));
	for (processorid_t cpu = 0; cpu < MAXCPU; cpu++)
		solaris_cpu[cpu].cpuid = cpu;
	kernel_api = api;
	mutex_init(&cpu_lock, "dtrace CPU state", MUTEX_DEFAULT, NULL);
	return 0;
}

void
raven_dtrace_cpu_fini(void)
{
	mutex_destroy(&cpu_lock);
	kernel_api = NULL;
}

processorid_t
raven_dtrace_current_cpu(void)
{
	return (processorid_t)kernel_api->current_cpu();
}

void
mutex_init(kmutex_t *lock, const char *name, int type, void *attributes)
{
	(void)name;
	(void)type;
	(void)attributes;
	kernel_api->mutex_init(lock);
}

void
mutex_destroy(kmutex_t *lock)
{
	kernel_api->mutex_destroy(lock);
}

void
mutex_enter(kmutex_t *lock)
{
	kernel_api->mutex_enter(lock);
}

void
mutex_exit(kmutex_t *lock)
{
	kernel_api->mutex_exit(lock);
}

int
raven_dtrace_mutex_owned(const kmutex_t *lock)
{
	return kernel_api->mutex_owned(lock);
}
