/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/cmn_err.h>
#include <sys/cpuvar.h>
#include <sys/cred.h>
#include <sys/eventhandler.h>
#include <sys/kernel.h>
#include <sys/kmem.h>
#include <sys/random.h>
#include <sys/systm.h>
#include <sys/taskq.h>
#include "engine_lifecycle.h"
#include "preload.h"

static int active;

static void
release_adapters(void)
{
	raven_dtrace_cpu_fini();
	raven_dtrace_cred_fini();
	raven_dtrace_kmem_fini();
}

int
raven_dtrace_activate(const struct raven_module_api_v1 *api, int (*start)(void))
{
	if (active)
		return EBUSY;

	int error;
	if ((error = raven_dtrace_bind_usercopy(api)) != 0 ||
	    (error = raven_dtrace_diagnostic_bind(api)) != 0 ||
	    (error = raven_dtrace_event_bind(api)) != 0 ||
	    (error = raven_dtrace_taskq_bind(api)) != 0 ||
	    (error = raven_dtrace_preload_bind(api)) != 0 ||
	    (error = raven_dtrace_random_bind(api)) != 0 ||
	    (error = raven_dtrace_kmem_init(api)) != 0)
		return error;

	error = raven_dtrace_cred_init(api);
	if (error != 0) {
		raven_dtrace_kmem_fini();
		return error;
	}
	error = raven_dtrace_cpu_init(api);
	if (error != 0) {
		raven_dtrace_cred_fini();
		raven_dtrace_kmem_fini();
		return error;
	}
	error = raven_dtrace_callout_bind(api);
	if (error == 0)
		error = start();
	if (error != 0) {
		release_adapters();
		return error;
	}
	active = 1;
	return 0;
}

int
raven_dtrace_deactivate(int (*stop)(void))
{
	if (!active)
		return ENXIO;
	int error = stop();
	if (error != 0)
		return error;
	release_adapters();
	active = 0;
	return 0;
}
