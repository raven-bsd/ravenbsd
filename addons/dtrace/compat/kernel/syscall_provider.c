/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/cpuvar.h>
#include <sys/cred.h>
#include <sys/dtrace.h>
#include <sys/dtrace_impl.h>
#include <sys/kmem.h>
#include <sys/systm.h>
#include "syscall_provider.h"

/* Bound the dense native-number table before allocating it. */
#define SYSCALL_LIMIT 4096

struct syscall_probe {
	dtrace_id_t armed;
	bool returning;
};

struct syscall_probes {
	struct syscall_probe entry;
	struct syscall_probe ret;
	bool named;
};

static const struct raven_module_api_v1 *kernel_api;
static dtrace_provider_id_t provider;
static struct syscall_probes *calls;
static size_t call_slots;
static struct syscall_probes raw;
/* The engine serializes enable and disable with dtrace_lock. */
static size_t entry_count;
static size_t return_count;

static void
fire(const struct raven_module_syscall_event *event, bool returning)
{
	struct syscall_probes *probes = &raw;
	if (event->number < call_slots && calls[event->number].named)
		probes = &calls[event->number];
	struct syscall_probe *probe = returning ? &probes->ret : &probes->entry;
	dtrace_id_t id = __atomic_load_n(&probe->armed, __ATOMIC_ACQUIRE);
	if (id == DTRACE_IDNONE)
		return;

	if (returning) {
		dtrace_probe(id, (uintptr_t)event->result, event->error, event->number, 0, 0);
		return;
	}

	/* Only the sixth argument and syscall number need the provider's
	 * getargval method. The native hook pins this scope with IRQs masked. */
	cpu_core_t *cpu = &cpu_core[curcpu];
	const struct raven_module_syscall_event *previous = cpu->cpuc_dtrace_syscall;
	cpu->cpuc_dtrace_syscall = event;
	dtrace_probe(id, event->arguments[0], event->arguments[1], event->arguments[2],
	    event->arguments[3], event->arguments[4]);
	cpu->cpuc_dtrace_syscall = previous;
}

static void
entry(const struct raven_module_syscall_event *event)
{
	fire(event, false);
}

static void
returned(const struct raven_module_syscall_event *event)
{
	fire(event, true);
}

static void
provide(void *arg, dtrace_probedesc_t *description)
{
	/* Native syscall names are fixed at boot; attach provides them all. */
	(void)arg;
	(void)description;
}

static void
enable(void *arg, dtrace_id_t id, void *data)
{
	(void)arg;
	struct syscall_probe *probe = data;
	size_t *count = probe->returning ? &return_count : &entry_count;
	__atomic_store_n(&probe->armed, id, __ATOMIC_RELEASE);
	if ((*count)++ == 0)
		kernel_api->syscall_hook(probe->returning, probe->returning ? returned : entry);
}

static void
disable(void *arg, dtrace_id_t id, void *data)
{
	(void)arg;
	(void)id;
	struct syscall_probe *probe = data;
	size_t *count = probe->returning ? &return_count : &entry_count;
	__atomic_store_n(&probe->armed, DTRACE_IDNONE, __ATOMIC_RELEASE);
	if (--*count == 0)
		kernel_api->syscall_hook(probe->returning, NULL);
	/* The original engine rendezvouses after dtps_disable returns. */
}

static void
destroy(void *arg, dtrace_id_t id, void *data)
{
	(void)arg;
	(void)id;
	(void)data;
	/* The whole table stays live through the provider unregister. */
}

static void
describe(void *arg, dtrace_id_t id, void *data, dtrace_argdesc_t *desc)
{
	(void)arg;
	(void)id;
	const struct syscall_probe *probe = data;
	int index = desc->dtargd_ndx;
	if (index < 0 || index >= (probe->returning ? 3 : 7)) {
		desc->dtargd_ndx = DTRACE_ARGNONE;
		return;
	}
	desc->dtargd_mapping = index;
	desc->dtargd_xlate[0] = '\0';
	/* Both supported Raven syscall ABIs are LP64. */
	strcpy(desc->dtargd_native, probe->returning && index == 0 ? "long" : "unsigned long");
}

static uint64_t
get_argument(void *arg, dtrace_id_t id, void *data, int index, int frames)
{
	(void)arg;
	(void)id;
	(void)frames;
	const struct syscall_probe *probe = data;
	cpu_core_t *cpu = &cpu_core[curcpu];
	const struct raven_module_syscall_event *event = cpu->cpuc_dtrace_syscall;
	if (!probe->returning && event != NULL) {
		if (index == 5)
			return event->arguments[5];
		if (index == 6)
			return event->number;
	}
	cpu->cpuc_dtrace_flags |= CPU_DTRACE_ILLOP;
	return 0;
}

static const dtrace_pops_t operations = {
	.dtps_provide = provide,
	.dtps_enable = enable,
	.dtps_disable = disable,
	.dtps_getargdesc = describe,
	.dtps_getargval = get_argument,
	.dtps_destroy = destroy,
};

static const dtrace_pattr_t attributes = {
	.dtpa_provider = { DTRACE_STABILITY_EVOLVING, DTRACE_STABILITY_EVOLVING,
	    DTRACE_CLASS_COMMON },
	.dtpa_mod = { DTRACE_STABILITY_PRIVATE, DTRACE_STABILITY_PRIVATE,
	    DTRACE_CLASS_UNKNOWN },
	.dtpa_func = { DTRACE_STABILITY_PRIVATE, DTRACE_STABILITY_PRIVATE,
	    DTRACE_CLASS_ISA },
	.dtpa_name = { DTRACE_STABILITY_EVOLVING, DTRACE_STABILITY_EVOLVING,
	    DTRACE_CLASS_COMMON },
	.dtpa_args = { DTRACE_STABILITY_PRIVATE, DTRACE_STABILITY_PRIVATE,
	    DTRACE_CLASS_ISA },
};

int
raven_dtrace_syscalls_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, syscall_hook) +
	    sizeof(api->syscall_hook) || api->syscall_name == NULL ||
	    api->syscall_hook == NULL)
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

static void
create_probes(struct syscall_probes *probes, const char *name)
{
	probes->named = true;
	probes->ret.returning = true;
	dtrace_probe_create(provider, "raven", name, "entry", 0, &probes->entry);
	dtrace_probe_create(provider, "raven", name, "return", 0, &probes->ret);
}

int
raven_dtrace_syscalls_attach(void)
{
	size_t slots = 0;
	size_t count = 0;
	struct raven_module_syscall_name item;
	for (; count < SYSCALL_LIMIT; count++) {
		int error = kernel_api->syscall_name(count, &item);
		if (error == ENOENT)
			break;
		if (error != 0)
			return error;
		if (item.number >= SYSCALL_LIMIT || item.length >= DTRACE_FUNCNAMELEN)
			return EOVERFLOW;
		if (slots <= item.number)
			slots = item.number + 1;
	}
	if (count == 0 || count == SYSCALL_LIMIT)
		return EINVAL;

	int error = dtrace_register("syscall", &attributes, DTRACE_PRIV_KERNEL,
	    NULL, &operations, NULL, &provider);
	if (error != 0)
		return error;

	call_slots = slots;
	calls = kmem_zalloc(call_slots * sizeof(*calls), KM_SLEEP);
	create_probes(&raw, "raw");
	for (size_t index = 0; index < count; index++) {
		char name[DTRACE_FUNCNAMELEN];
		/* The authenticated kernel exposes an immutable compile-time table. */
		VERIFY(kernel_api->syscall_name(index, &item) == 0);
		for (size_t byte = 0; byte < item.length; byte++) {
			char ch = item.name[byte];
			name[byte] = ch >= 'A' && ch <= 'Z' ? ch - 'A' + 'a' : ch;
		}
		name[item.length] = '\0';
		create_probes(&calls[item.number], name);
	}
	return 0;
}

int
raven_dtrace_syscalls_detach(void)
{
	int error = dtrace_unregister(provider);
	if (error != 0)
		return error;
	/* Unregister succeeds only with no enabled probes and rendezvouses
	 * before destroying them, so neither hook can still read this table. */
	VERIFY(entry_count == 0 && return_count == 0);
	kmem_free(calls, call_slots * sizeof(*calls));
	calls = NULL;
	call_slots = 0;
	provider = 0;
	return 0;
}
