/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Host services the NetBSD drivers call but that are not hardware access:
 * deferred work, soft interrupts, producer/consumer queues, event counters,
 * spl levels and the observability sysctl stubs.  The rump host is single
 * threaded; deferred work runs from the host service loop, never inline
 * under a driver lock.
 */

#include <rump_kpi.h>
#include <sys/systm.h>
#include <sys/intr.h>
#include <sys/workqueue.h>
#include <sys/pcq.h>
#include <sys/evcnt.h>
#include <sys/syslog.h>

#define MAX_SOFTINTS	16
#define MAX_WORKQUEUES	8

struct lwp *curlwp = (struct lwp *)1;
int ncpu = 1;

struct softint {
	void (*func)(void *);
	void *arg;
	int pending;
	int used;
};

struct workqueue {
	workqueue_func_t func;
	void *context;
	struct work *head;
	struct work *tail;
	struct workqueue *next;
};

static struct softint softints[MAX_SOFTINTS];
static struct workqueue *workqueues;

void *
softint_establish(unsigned int flags, softint_func_t func, void *arg)
{
	int i;

	(void)flags;
	for (i = 0; i < MAX_SOFTINTS; i++) {
		if (softints[i].used == 0) {
			softints[i].func = func;
			softints[i].arg = arg;
			softints[i].pending = 0;
			softints[i].used = 1;
			return &softints[i];
		}
	}
	return NULL;
}

void
softint_schedule(void *cookie)
{
	struct softint *soft = cookie;

	if (soft != NULL)
		soft->pending = 1;
}

void
softint_disestablish(void *cookie)
{
	struct softint *soft = cookie;

	if (soft != NULL) {
		soft->used = 0;
		soft->pending = 0;
	}
}

void
rump_host_softint_run(void)
{
	int i, ran;

	do {
		ran = 0;
		for (i = 0; i < MAX_SOFTINTS; i++) {
			if (softints[i].used != 0 && softints[i].pending != 0) {
				softints[i].pending = 0;
				softints[i].func(softints[i].arg);
				ran = 1;
			}
		}
	} while (ran != 0);
}

int
workqueue_create(struct workqueue **wqp, const char *name, workqueue_func_t func,
    void *context, pri_t priority, int ipl, int flags)
{
	struct workqueue *queue;

	(void)name;
	(void)priority;
	(void)ipl;
	(void)flags;
	if (wqp == NULL || func == NULL)
		return EINVAL;
	queue = kmem_zalloc(sizeof(*queue), KM_SLEEP);
	if (queue == NULL)
		return ENOMEM;
	queue->func = func;
	queue->context = context;
	queue->next = workqueues;
	workqueues = queue;
	*wqp = queue;
	return 0;
}

void
workqueue_destroy(struct workqueue *queue)
{
	struct workqueue **slot;

	if (queue == NULL)
		return;
	for (slot = &workqueues; *slot != NULL; slot = &(*slot)->next) {
		if (*slot == queue) {
			*slot = queue->next;
			break;
		}
	}
	kmem_free(queue, sizeof(*queue));
}

int
workqueue_enqueue(struct workqueue *queue, struct work *work, void *cookie)
{
	(void)cookie;
	if (queue == NULL || work == NULL)
		return EINVAL;
	if (work->pending != 0)
		return 0;
	work->pending = 1;
	work->next = NULL;
	if (queue->tail != NULL)
		queue->tail->next = work;
	else
		queue->head = work;
	queue->tail = work;
	return 0;
}

static int
workqueue_run_one(struct workqueue *queue)
{
	struct work *work;

	work = queue->head;
	if (work == NULL)
		return 0;
	queue->head = work->next;
	if (queue->head == NULL)
		queue->tail = NULL;
	work->pending = 0;
	queue->func(work, queue->context);
	return 1;
}

void
workqueue_wait(struct workqueue *queue, struct work *work)
{
	if (queue == NULL || work == NULL)
		return;
	while (work->pending != 0) {
		if (workqueue_run_one(queue) == 0)
			break;
	}
}

void
rump_host_workqueue_run(void)
{
	struct workqueue *queue;
	int ran;

	do {
		ran = 0;
		for (queue = workqueues; queue != NULL; queue = queue->next)
			ran |= workqueue_run_one(queue);
	} while (ran != 0);
}

struct pcq {
	size_t maxitems;
	size_t count;
	size_t head;
	void **items;
};

pcq_t *
pcq_create(size_t maxitems, int flags)
{
	pcq_t *queue;

	(void)flags;
	queue = kmem_zalloc(sizeof(*queue), KM_SLEEP);
	if (queue == NULL)
		return NULL;
	queue->items = kmem_zalloc(sizeof(*queue->items) * maxitems, KM_SLEEP);
	if (queue->items == NULL) {
		kmem_free(queue, sizeof(*queue));
		return NULL;
	}
	queue->maxitems = maxitems;
	return queue;
}

void
pcq_destroy(pcq_t *queue)
{
	if (queue == NULL)
		return;
	kmem_free(queue->items, sizeof(*queue->items) * queue->maxitems);
	kmem_free(queue, sizeof(*queue));
}

int
pcq_put(pcq_t *queue, void *item)
{
	if (queue == NULL || queue->count >= queue->maxitems)
		return 0;
	queue->items[(queue->head + queue->count) % queue->maxitems] = item;
	queue->count++;
	return 1;
}

void *
pcq_get(pcq_t *queue)
{
	void *item;

	if (queue == NULL || queue->count == 0)
		return NULL;
	item = queue->items[queue->head];
	queue->head = (queue->head + 1) % queue->maxitems;
	queue->count--;
	return item;
}

void
evcnt_attach_dynamic(struct evcnt *counter, int type, struct evcnt *parent,
    const char *group, const char *name)
{
	(void)type;
	(void)parent;
	if (counter == NULL)
		return;
	counter->ev_count = 0;
	counter->ev_group = group;
	counter->ev_name = name;
	counter->ev_next = NULL;
}

void
evcnt_detach(struct evcnt *counter)
{
	(void)counter;
}

void
log(int level, const char *format, ...)
{
	va_list ap;
	static const char *const names[] = {
		"emerg", "alert", "crit", "err", "warning", "notice", "info",
		"debug"
	};

	if (level >= 0 && level <= LOG_DEBUG)
		rump_host_printf("%s: ", names[level]);
	va_start(ap, format);
	rump_host_vprintf(format, ap);
	va_end(ap);
}

int
splnet(void)
{
	return 0;
}

int
splx(int level)
{
	(void)level;
	return 0;
}

int
splraise(int level)
{
	(void)level;
	return 0;
}

int
spllower(int level)
{
	(void)level;
	return 0;
}

int
kpreempt_disable_count(void)
{
	return 0;
}

void
kpreempt_disable(void)
{
}

void
kpreempt_enable(void)
{
}

int
sysctl_createv(struct sysctllog **log, int flags,
    const struct sysctlnode **parent, const struct sysctlnode **node, int flags2,
    int type, const char *name, const char *description, ...)
{
	(void)log;
	(void)flags;
	(void)parent;
	(void)node;
	if (node != NULL)
		*node = NULL;
	(void)flags2;
	(void)type;
	(void)name;
	(void)description;
	return 0;
}

void
sysctl_teardown(struct sysctllog **log)
{
	(void)log;
}

/*
 * The virtqueue layer prints the negotiated feature bits with snprintb(3).
 * The host has no bit-string formatter; the value is logged in hex, which
 * keeps the negotiation observable without changing it.
 */
char *
snprintb(char *buffer, size_t size, const char *format, uint64_t value)
{
	(void)format;
	snprintf(buffer, size, "0x%llx", (unsigned long long)value);
	return buffer;
}
