/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/cred.h>
#include <sys/kmem.h>
#include <sys/proc.h>

static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_cred_init(const struct raven_module_api_v1 *api)
{
	if (kernel_api != NULL)
		return EBUSY;
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, current_credentials) +
	    sizeof(api->current_credentials))
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

void
raven_dtrace_cred_fini(void)
{
	kernel_api = NULL;
}

bool
raven_dtrace_cred_is_root(const cred_t *cred)
{
	return cred != NULL && crgetuid(cred) == 0;
}

bool
raven_dtrace_cred_owns(const cred_t *consumer, const cred_t *target)
{
	return consumer != NULL && target != NULL &&
	    consumer->cr_uid == target->cr_uid &&
	    consumer->cr_uid == target->cr_ruid &&
	    consumer->cr_uid == target->cr_svuid &&
	    consumer->cr_gid == target->cr_gid &&
	    consumer->cr_gid == target->cr_rgid &&
	    consumer->cr_gid == target->cr_svgid;
}

cred_t *
raven_dtrace_cred_current(cred_t *out)
{
	struct raven_module_credentials ids;
	if (kernel_api == NULL || kernel_api->current_credentials(&ids) != 0)
		return NULL;
	*out = (cred_t) {
		.cr_uid = ids.euid,
		.cr_ruid = ids.uid,
		.cr_svuid = ids.suid,
		.cr_gid = ids.egid,
		.cr_rgid = ids.gid,
		.cr_svgid = ids.sgid,
	};
	return out;
}

int
raven_dtrace_thread_ids(struct raven_module_thread_ids *out)
{
	if (kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, current_thread_ids) +
	    sizeof(kernel_api->current_thread_ids))
		return ENOTSUP;
	return kernel_api->current_thread_ids(out);
}

cred_t *
raven_dtrace_cred_clone(const cred_t *cred)
{
	cred_t *copy = kmem_alloc(sizeof(*copy), KM_SLEEP);
	*copy = *cred;
	return copy;
}

void
raven_dtrace_cred_free(cred_t *cred)
{
	kmem_free(cred, sizeof(*cred));
}
