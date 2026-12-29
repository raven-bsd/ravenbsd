/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * VCHIQ platform capabilities from devd. Event coalescing is intentional:
 * the NetBSD ISR polls all shared remote events on each notification.
 */
#include <rump_kpi.h>
#include <raven_host_syscall.h>
#define RUMP__CURLWP_PRIVATE 1
#include <rump/rumpuser.h>
#include <time.h>

enum { RX = 5, TX = 6, INIT = 7, SIGNALED = 8 };
static long queue;

static int
subscribe(long source)
{
	long q = raven_syscall1(RAVEN_SYSCALL_EVQ_CREATE, 0);
	if (q < 0 || raven_syscall6(RAVEN_SYSCALL_EVQ_CTL, q,
	    1, source, SIGNALED, RX, 0) < 0)
		return -1;
	return q;
}

int vchiq_events_init(void) { return (queue = subscribe(RX)) < 0; }

static int
publish(int handle)
{
	/* VideoCore is outside the CPUs' inner-shareable domain. */
	__asm__ volatile("dsb sy" ::: "memory");
	return raven_syscall2(RAVEN_SYSCALL_EVENT_SIGNAL, handle, 1) < 0;
}

int vchiq_publish_slots(void) { return publish(INIT); }
int vchiq_signal_peer(void) { return publish(TX); }

static void
wait_event(long q, long timeout)
{
	struct { uint64_t cookie; uint32_t events, pad; } ev;
	long n = raven_syscall6(RAVEN_SYSCALL_EVQ_WAIT, q, (long)&ev, 1, timeout, 0, 0);
	if (n != 1 || ev.cookie != RX || ev.events != SIGNALED)
		panic("vchiq: platform event wait failed: %ld", n);
	__asm__ volatile("dmb sy" ::: "memory");
}

void vchiq_wait_event(void) { wait_event(queue, 0); }

/* Exercise the exact runtime and event path without a device grant. */
extern int kthread_create(int, int, void *, void (*)(void *),
    void *, struct lwp **, const char *, ...);
static struct lwp *origin;
static kmutex_t lock;
static kcondvar_t ready;
static int started, outgoing, incoming;
enum { ROUNDS = 512 };

static void
respond(void *arg)
{
	(void)arg;
	int q = subscribe(outgoing);
	if (q < 0 || !rumpuser_curlwp() || rumpuser_curlwp() == origin)
		panic("vchiq: worker identity or subscription failed");
	mutex_enter(&lock);
	started = 1;
	cv_signal(&ready);
	mutex_exit(&lock);
	for (int i = 0; i < ROUNDS; i++) {
		wait_event(q, 2000000000);
		if (publish(incoming))
			panic("vchiq: event reply failed");
	}
}

static uint64_t
now_ns(void)
{
	int64_t sec;
	long ns;
	if (rumpuser_clock_gettime(RUMPUSER_CLOCK_ABSMONO, &sec, &ns))
		panic("vchiq: monotonic clock unavailable");
	return (uint64_t)sec * 1000000000 + ns;
}

int
vchiq_event_test(void)
{
	origin = rumpuser_curlwp();
	outgoing = raven_syscall1(RAVEN_SYSCALL_EVENT_CREATE, 0);
	incoming = raven_syscall1(RAVEN_SYSCALL_EVENT_CREATE, 0);
	int q = subscribe(incoming);
	if (q < 0 || outgoing < 0)
		return 1;
	mutex_init(&lock, 0, 0);
	cv_init(&ready, "test");
	mutex_enter(&lock);
	if (kthread_create(0, 0, NULL, respond, NULL, NULL, "vchiq-test"))
		return 1;
	while (!started)
		cv_wait(&ready, &lock);
	mutex_exit(&lock);
	uint64_t start = now_ns();
	struct timespec before, after;
	int timed = clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &before) == 0;
	for (int i = 0; i < ROUNDS; i++) {
		if (publish(outgoing))
			return 1;
		wait_event(q, 2000000000);
	}
	uint64_t elapsed = now_ns() - start;
	if (timed && elapsed && !clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &after)) {
		int64_t cpu = (after.tv_sec - before.tv_sec) * 1000000000LL
		    + after.tv_nsec - before.tv_nsec;
		rump_host_printf("vchiq: event saturation CPU %lld us, wall %llu us\n",
		    (long long)(cpu / 1000), (unsigned long long)(elapsed / 1000));
	}
	rump_host_printf("vchiq: %d event round trips, mean %llu ns\n",
	    ROUNDS, (unsigned long long)(elapsed / ROUNDS));
	return 0;
}
