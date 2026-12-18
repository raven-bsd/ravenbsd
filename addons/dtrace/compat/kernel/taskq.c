/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/kmem.h>
#include <sys/taskq.h>

struct taskq {
	struct raven_module_taskq native;
};

static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_taskq_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, taskq_destroy) +
	    sizeof(api->taskq_destroy))
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

taskq_t *
taskq_create(const char *name, int threads, int priority, int minalloc,
    int maxalloc, unsigned flags)
{
	(void)name;
	(void)priority;
	/* The engine uses an ordinary serial queue, with no preallocation. */
	if (threads != 1 || minalloc != 0 || maxalloc != 0 || flags != 0)
		return NULL;
	taskq_t *queue = kmem_zalloc(sizeof (*queue), KM_SLEEP);
	if (kernel_api->taskq_init(&queue->native) != 0) {
		kmem_free(queue, sizeof (*queue));
		return NULL;
	}
	return queue;
}

taskqid_t
taskq_dispatch(taskq_t *queue, task_func_t *function, void *argument, unsigned flags)
{
	if (queue == NULL || function == NULL || (flags != TQ_SLEEP && flags != TQ_NOSLEEP))
		return TASKQID_INVALID;
	return kernel_api->taskq_dispatch(&queue->native, flags == TQ_SLEEP, function, argument);
}

void
taskq_destroy(taskq_t *queue)
{
	if (queue == NULL)
		return;
	kernel_api->taskq_destroy(&queue->native);
	kmem_free(queue, sizeof (*queue));
}
