/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <sys/callout.h>
#include <sys/kernel.h>

int hz = 1000;
static callout_t *pending;

static uint64_t
clock_us(void)
{
	struct timeval tv;
	getmicrouptime(&tv);
	return (uint64_t)tv.tv_sec * 1000000 + tv.tv_usec;
}

void
callout_init(callout_t *c, unsigned int flags)
{
	(void)flags;
	memset(c, 0, sizeof(*c));
}

bool
callout_stop(callout_t *c)
{
	bool fired = c->fired;
	callout_t **p = &pending;
	while (*p != NULL && *p != c)
		p = &(*p)->next;
	if (*p == c)
		*p = c->next;
	c->next = NULL;
	c->pending = c->fired = false;
	return fired;
}

bool
callout_halt(callout_t *c, void *lock)
{
	KASSERT(lock == NULL || mutex_owned(lock));
	callout_stop(c);
	/* No other thread can be executing a callback. */
	return false;
}

void
callout_destroy(callout_t *c)
{
	KASSERT(!c->invoking);
	callout_stop(c);
}

void
callout_setfunc(callout_t *c, void (*fn)(void *), void *arg)
{
	KASSERT(fn != NULL);
	c->func = fn;
	c->arg = arg;
}

void
callout_schedule(callout_t *c, int ticks)
{
	KASSERT(c->func != NULL);
	KASSERT(ticks >= 0);
	callout_stop(c);
	c->deadline = clock_us() + (uint64_t)MAX(ticks, 1) * 1000000 / hz;
	c->pending = true;
	c->next = pending;
	pending = c;
}

void
callout_reset(callout_t *c, int ticks, void (*fn)(void *), void *arg)
{
	callout_setfunc(c, fn, arg);
	callout_schedule(c, ticks);
}

bool callout_pending(callout_t *c) { return c->pending; }
bool callout_expired(callout_t *c) { return c->fired; }
bool callout_active(callout_t *c) { return c->pending || c->fired; }
bool callout_invoking(callout_t *c) { return c->invoking; }
void callout_ack(callout_t *c) { c->invoking = false; }

/* EVQ_WAIT treats zero as infinite. Never sleep through an already due timer. */
uint64_t
rump_host_callout_wait_ns(uint64_t limit)
{
	if (pending == NULL)
		return limit;
	const uint64_t now = clock_us();
	for (callout_t *c = pending; c != NULL; c = c->next) {
		if (c->deadline <= now)
			return 1;
		uint64_t delta = c->deadline - now;
		if (delta <= limit / 1000)
			limit = delta * 1000;
	}
	return limit;
}

void
rump_host_callout_run(void)
{
	const uint64_t now = clock_us();
	/* Restart the search after callbacks: they may destroy other callouts. */
	for (;;) {
		callout_t *c;
		for (c = pending; c != NULL; c = c->next)
			if (c->deadline <= now)
				break;
		if (c == NULL)
			return;
		callout_stop(c);
		c->fired = c->invoking = true;
		c->func(c->arg);
		c->invoking = false;
	}
}
