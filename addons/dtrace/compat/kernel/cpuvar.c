/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/cpuvar.h>
#include <sys/lock.h>
#include <sys/proc.h>
#include <sys/smp.h>
#include "kernel_stack.h"

cpu_core_t cpu_core[MAXCPU];
solaris_cpu_t solaris_cpu[MAXCPU];
kmutex_t cpu_lock;
static const struct raven_module_api_v1 *kernel_api;
static processorid_t online_cpus;
static bool watching_processes;

int
raven_dtrace_cpu_init(const struct raven_module_api_v1 *api)
{
	if (kernel_api != NULL)
		return EBUSY;
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, interrupt_restore) +
	    sizeof(api->interrupt_restore) || api->cpu_capacity != MAXCPU ||
	    api->online_cpus == NULL || api->cpu_call == NULL || api->mutex_owner == NULL ||
	    api->interrupt_disable == NULL || api->interrupt_restore == NULL)
		return ENOTSUP;
	uint32_t count = api->online_cpus();
	if (count == 0 || count > api->cpu_capacity)
		return ENOTSUP;

	online_cpus = (processorid_t)count;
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
	online_cpus = 0;
}

processorid_t
raven_dtrace_online_cpus(void)
{
	return online_cpus;
}

int
raven_dtrace_cpu_call(processorid_t cpu, raven_module_cpu_fn *action, void *arg)
{
	return kernel_api->cpu_call(cpu, action, arg);
}

int
raven_dtrace_lock_owner(const kmutex_t *lock, const void **owner)
{
	return kernel_api->mutex_owner(lock, owner);
}

processorid_t
raven_dtrace_current_cpu(void)
{
	return (processorid_t)kernel_api->current_cpu();
}

kthread_t *
raven_dtrace_current_thread(void)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, current_thread_tag) +
	    sizeof(kernel_api->current_thread_tag))
		return NULL;
	return (kthread_t *)(uintptr_t)kernel_api->current_thread_tag();
}

int
raven_dtrace_copy_exec(bool args, uint8_t *dest, size_t capacity, size_t *written)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, copy_exec_metadata) +
	    sizeof(kernel_api->copy_exec_metadata) || kernel_api->copy_exec_metadata == NULL)
		return ENOTSUP;
	return kernel_api->copy_exec_metadata(args, dest, capacity, written);
}

uint32_t
raven_dtrace_errno(void)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, current_syscall_errno) +
	    sizeof(kernel_api->current_syscall_errno) || kernel_api->current_syscall_errno == NULL)
		return 0;
	return kernel_api->current_syscall_errno();
}

int
raven_dtrace_progeny_of(int32_t pid, bool *matches)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, current_progeny_of) +
	    sizeof(kernel_api->current_progeny_of) || kernel_api->current_progeny_of == NULL)
		return ENOTSUP;
	return kernel_api->current_progeny_of(pid, matches);
}

uint64_t
raven_dtrace_thread_sequence(void)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, current_thread_sequence) +
	    sizeof(kernel_api->current_thread_sequence) || kernel_api->current_thread_sequence == NULL)
		return 0;
	return kernel_api->current_thread_sequence();
}

int
raven_dtrace_post_signal(uint64_t signal)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, post_trace_signal) +
	    sizeof(kernel_api->post_trace_signal) || kernel_api->post_trace_signal == NULL)
		return ENOTSUP;
	return kernel_api->post_trace_signal(signal);
}

int
raven_dtrace_process_identity(struct raven_module_process_identity *identity)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, current_process_identity) +
	    sizeof(kernel_api->current_process_identity) || kernel_api->current_process_identity == NULL)
		return ENOTSUP;
	return kernel_api->current_process_identity(identity);
}

int
raven_dtrace_helper_owner(int32_t pid, proc_t **owner)
{
	*owner = NULL;
	if (pid < 0)
		return EINVAL;
	struct raven_module_process_identity identity;
	int error = raven_dtrace_process_identity(&identity);
	if (error != 0)
		return error;
	if ((uint64_t)pid != identity.pid)
		return ENOTSUP;
	*owner = (proc_t *)(uintptr_t)identity.token;
	return 0;
}

proc_t *
raven_dtrace_current_process(void)
{
	struct raven_module_process_identity identity;
	if (raven_dtrace_process_identity(&identity) != 0)
		return NULL;
	return (proc_t *)(uintptr_t)identity.token;
}

void *
raven_dtrace_helpers(const proc_t *process)
{
	return process == NULL ? NULL : kernel_api->process_helper_get(process);
}

void
raven_dtrace_set_helpers(const proc_t *process, void *helper)
{
	kernel_api->process_helper_set(process, helper);
}

uint64_t
raven_dtrace_process_pid(const proc_t *process)
{
	return kernel_api->process_pid(process);
}

int
raven_dtrace_process_watch(void (*change)(const void *, const void *))
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, process_unwatch) +
	    sizeof(kernel_api->process_unwatch) || kernel_api->process_watch == NULL ||
	    kernel_api->process_unwatch == NULL || kernel_api->process_helper_get == NULL ||
	    kernel_api->process_helper_set == NULL || kernel_api->process_pid == NULL)
		return ENOTSUP;
	int error = kernel_api->process_watch(change);
	if (error == 0)
		watching_processes = true;
	return error;
}

void
raven_dtrace_process_unwatch(void)
{
	if (watching_processes) {
		kernel_api->process_unwatch();
		watching_processes = false;
	}
}

size_t
raven_dtrace_kernel_stack(uintptr_t frame, size_t skip, uintptr_t *pcs, size_t capacity)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, kernel_stack) +
	    sizeof(kernel_api->kernel_stack) || kernel_api->kernel_stack == NULL)
		return 0;
	return kernel_api->kernel_stack(frame, skip, pcs, capacity);
}

int
raven_dtrace_kernel_stack_word(uintptr_t address, uint64_t *value)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, kernel_stack_word) +
	    sizeof(kernel_api->kernel_stack_word) || kernel_api->kernel_stack_word == NULL)
		return ENOTSUP;
	return kernel_api->kernel_stack_word(address, value);
}

uintptr_t
dtrace_interrupt_disable(void)
{
	return kernel_api->interrupt_disable();
}

void
dtrace_interrupt_enable(uintptr_t cookie)
{
	kernel_api->interrupt_restore(cookie);
}

bool
raven_dtrace_probe_enter(bool error_probe, uintptr_t *out)
{
	uintptr_t cookie = dtrace_interrupt_disable();
	cpu_core_t *cpu = &cpu_core[curcpu];
	if (cpu->cpuc_dtrace_depth != 0 &&
	    (!error_probe || cpu->cpuc_dtrace_depth != 1)) {
		dtrace_interrupt_enable(cookie);
		return false;
	}
	cpu->cpuc_dtrace_depth++;
	*out = cookie;
	return true;
}

void
raven_dtrace_probe_exit(uintptr_t cookie)
{
	cpu_core[curcpu].cpuc_dtrace_depth--;
	dtrace_interrupt_enable(cookie);
}

int
raven_dtrace_read_register(bool user, uint32_t index, uint64_t *value)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, current_register) +
	    sizeof(kernel_api->current_register))
		return ENOENT;
	return kernel_api->current_register(user, index, value);
}

bool
raven_dtrace_vtime_supported(void)
{
	return kernel_api != NULL &&
	    kernel_api->size >= offsetof(struct raven_module_api_v1, trace_runtime_pause) +
	    sizeof(kernel_api->trace_runtime_pause) &&
	    kernel_api->current_runtime_ns != NULL && kernel_api->trace_runtime_pause != NULL;
}

uint64_t
raven_dtrace_vtime_ns(void)
{
	return kernel_api->current_runtime_ns();
}

void
raven_dtrace_vtime_pause(void)
{
	kernel_api->trace_runtime_pause(true);
}

void
raven_dtrace_vtime_resume(void)
{
	kernel_api->trace_runtime_pause(false);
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
