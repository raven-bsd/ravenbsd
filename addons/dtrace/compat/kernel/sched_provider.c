/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/dtrace.h>
#include <sys/systm.h>
#include "sched_provider.h"

static const struct raven_module_api_v1 *kernel_api;
static dtrace_provider_id_t provider;
static dtrace_id_t on_id;
static dtrace_id_t off_id;

static void
on_cpu(uint64_t unused_tid, uint64_t unused_pid)
{
	(void)unused_tid;
	(void)unused_pid;
	dtrace_id_t id = __atomic_load_n(&on_id, __ATOMIC_ACQUIRE);
	if (id != DTRACE_IDNONE)
		dtrace_probe(id, 0, 0, 0, 0, 0);
}

static void
off_cpu(uint64_t next_tid, uint64_t next_pid)
{
	dtrace_id_t id = __atomic_load_n(&off_id, __ATOMIC_ACQUIRE);
	if (id != DTRACE_IDNONE)
		dtrace_probe(id, next_tid, next_pid, 0, 0, 0);
}

static void
provide(void *arg, dtrace_probedesc_t *description)
{
	(void)arg;
	(void)description;
}

static void
enable(void *arg, dtrace_id_t id, void *data)
{
	(void)arg;
	dtrace_id_t *armed = data;
	bool on = armed == &on_id;
	__atomic_store_n(armed, id, __ATOMIC_RELEASE);
	kernel_api->sched_hook(on, on ? on_cpu : off_cpu);
}

static void
disable(void *arg, dtrace_id_t id, void *data)
{
	(void)arg;
	(void)id;
	dtrace_id_t *armed = data;
	__atomic_store_n(armed, DTRACE_IDNONE, __ATOMIC_RELEASE);
	kernel_api->sched_hook(armed == &on_id, NULL);
	/* The engine rendezvouses after dtps_disable returns. */
}

static void
describe(void *arg, dtrace_id_t id, void *data, dtrace_argdesc_t *desc)
{
	(void)arg;
	(void)id;
	if (data != &off_id || desc->dtargd_ndx < 0 || desc->dtargd_ndx >= 2) {
		desc->dtargd_ndx = DTRACE_ARGNONE;
		return;
	}
	desc->dtargd_mapping = desc->dtargd_ndx;
	desc->dtargd_xlate[0] = '\0';
	strcpy(desc->dtargd_native, "unsigned long");
}

static void
destroy(void *arg, dtrace_id_t id, void *data)
{
	(void)arg;
	(void)id;
	(void)data;
}

static const dtrace_pops_t operations = {
	.dtps_provide = provide,
	.dtps_enable = enable,
	.dtps_disable = disable,
	.dtps_getargdesc = describe,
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
raven_dtrace_sched_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, sched_hook) +
	    sizeof(api->sched_hook) || api->sched_hook == NULL)
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

int
raven_dtrace_sched_attach(void)
{
	int error = dtrace_register("sched", &attributes, DTRACE_PRIV_KERNEL,
	    NULL, &operations, NULL, &provider);
	if (error != 0)
		return error;
	dtrace_probe_create(provider, "", "", "on-cpu", 0, &on_id);
	dtrace_probe_create(provider, "", "", "off-cpu", 0, &off_id);
	return 0;
}

int
raven_dtrace_sched_detach(void)
{
	return dtrace_unregister(provider);
}
