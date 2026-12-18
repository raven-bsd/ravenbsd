/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_TASKQ_H
#define RAVEN_DTRACE_SYS_TASKQ_H

#include <raven_module.h>

#define TQ_SLEEP 0
#define TQ_NOSLEEP 1
#define TASKQID_INVALID ((taskqid_t)0)

typedef struct taskq taskq_t;
typedef uintptr_t taskqid_t;
typedef raven_module_task_fn task_func_t;

int raven_dtrace_taskq_bind(const struct raven_module_api_v1 *);
taskq_t *taskq_create(const char *, int, int, int, int, unsigned);
taskqid_t taskq_dispatch(taskq_t *, task_func_t *, void *, unsigned);
void taskq_destroy(taskq_t *);

#endif
