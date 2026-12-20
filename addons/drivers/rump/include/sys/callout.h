/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RUMP_HOST_CALLOUT_H
#define RUMP_HOST_CALLOUT_H
#include <rump_kpi.h>

/* Dispatched on the host service thread, after driver locks are released. */
typedef struct callout {
	struct callout *next;
	void (*func)(void *);
	void *arg;
	uint64_t deadline;
	bool pending, fired, invoking;
} callout_t;
#define CALLOUT_MPSAFE 0x100
void callout_init(callout_t *, unsigned int);
void callout_destroy(callout_t *);
void callout_setfunc(callout_t *, void (*)(void *), void *);
void callout_reset(callout_t *, int, void (*)(void *), void *);
void callout_schedule(callout_t *, int);
bool callout_stop(callout_t *);
bool callout_halt(callout_t *, void *);
bool callout_pending(callout_t *);
bool callout_expired(callout_t *);
bool callout_active(callout_t *);
bool callout_invoking(callout_t *);
void callout_ack(callout_t *);
uint64_t rump_host_callout_wait_ns(uint64_t);
void rump_host_callout_run(void);
#endif
