/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Deferred work queues for the rump host.  A work item is queued while the
 * caller may hold a lock; the host service loop runs it after the interrupt
 * handler returns, outside every driver lock.
 */

#ifndef _RUMP_SYS_WORKQUEUE_H_
#define _RUMP_SYS_WORKQUEUE_H_

#include <rump_kpi.h>

#define WQ_PERCPU	0x01
#define WQ_MPSAFE	0x02

typedef int pri_t;

struct work {
	void (*func)(void *);
	void *arg;
	int pending;
	struct work *next;
};

struct workqueue;
typedef void (*workqueue_func_t)(struct work *, void *);

int workqueue_create(struct workqueue **, const char *, workqueue_func_t,
    void *, pri_t, int, int);
void workqueue_destroy(struct workqueue *);
int workqueue_enqueue(struct workqueue *, struct work *, void *);
void workqueue_wait(struct workqueue *, struct work *);
void rump_host_workqueue_run(void);

#endif /* _RUMP_SYS_WORKQUEUE_H_ */
