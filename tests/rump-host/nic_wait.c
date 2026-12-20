/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Drive the production service loop with a deterministic clock and fake IRQ.
 */
#include <assert.h>
#include "../../addons/drivers/rump/src/nic.c"

static uint8_t dma[1024 * 1024] __attribute__((aligned(4096)));
static struct ifnet interface;
struct ifnet *rump_host_ifnet = &interface;
bool rump_host_trace;
static unsigned waits, signals, fired;
static long tx_handle = -1;
static long next_handle = 16;
static uint64_t now;
static callout_t timer, later;

void panic(const char *fmt, ...) { (void)fmt; abort(); }
void *kmem_zalloc(size_t n, int flags) { (void)flags; return calloc(1, n); }
void mutex_enter(kmutex_t *m) { (void)m; }
void mutex_exit(kmutex_t *m) { (void)m; }
void rump_host_printf(const char *fmt, ...) { (void)fmt; }
void rump_host_workqueue_run(void) {}
void rump_host_softint_run(void) {}
void if_schedule_deferred_start(struct ifnet *ifp) { (void)ifp; abort(); }
int ifq_enqueue(struct ifnet *ifp, struct mbuf *m) { (void)ifp; (void)m; abort(); }
struct mbuf *rump_m_getcl_tx(void) { abort(); }
const char *ether_sprintf(const uint8_t *mac) { (void)mac; return "02:00:00:00:00:01"; }
void getmicrouptime(struct timeval *tv)
{
	tv->tv_sec = now / 1000000;
	tv->tv_usec = now % 1000000;
}

static void fire(void *arg)
{
	assert(arg == &timer);
	fired++;
	callout_stop(&later);
}
static int init(struct ifnet *ifp)
{
	(void)ifp;
	callout_init(&timer, 0);
	callout_init(&later, 0);
	callout_reset(&timer, 17, fire, &timer);
	callout_reset(&later, 23, fire, &later);
	return 0;
}
int rump_host_intr_wait(int timeout)
{
	(void)timeout;
	static const uint8_t frame[64];
	rump_nic_input(frame, sizeof(frame));
	return 0;
}
long raven_syscall1(long nr, long arg)
{
	(void)arg;
	if (nr == RAVEN_SYSCALL_EVQ_CREATE || nr == RAVEN_SYSCALL_EVENT_CREATE)
		return next_handle++;
	assert(nr == RAVEN_SYSCALL_IRQ_ACK);
	return 0;
}
long raven_syscall2(long nr, long arg, long value)
{
	if (nr == RAVEN_SYSCALL_DMA_INFO) {
		uint64_t info[2] = {0x100000, sizeof(dma)};
		memcpy((void *)value, info, sizeof(info));
		return 0;
	}
	assert(nr == RAVEN_SYSCALL_EVENT_SIGNAL && arg != tx_handle);
	signals++;
	return 0;
}
long raven_syscall6(long nr, long a, long b, long c, long d, long e, long f)
{
	(void)a; (void)f;
	if (nr == RAVEN_SYSCALL_SCHEME_REGISTER)
		return next_handle++;
	if (nr == RAVEN_SYSCALL_EVQ_CTL) {
		if (e == 3) {
			assert(d == 8);
			tx_handle = c;
		}
		return 0;
	}
	assert(nr == RAVEN_SYSCALL_EVQ_WAIT && c == 1);
	struct raven_nic_header *h = (void *)ring.memory;
	struct raven_nic_desc *tx = (void *)(ring.memory + sizeof(*h) +
	    h->rx_count * sizeof(*tx));
	uint64_t cookie;
	switch (waits++) {
	case 0:
		assert(d == 17000000); /* earliest callout, even before start */
		now += 17000;
		started = true;
		return 0;
	case 1:
		assert(fired == 1 && d == 1000000); /* legacy client */
		assert(tx_handle >= 0);
		cookie = 3; /* client signals TX */
		break;
	case 2:
		assert(d >= 50000000 && d <= 1000000000 && signals == 0);
		cookie = 2; /* real RX through the interrupt path */
		break;
	case 3:
		assert(signals == 1 && ring.rx_prod == 1);
		/* Simulate a full private TX queue: leave a valid descriptor
		 * pending until the next retry. */
		*tx = (struct raven_nic_desc){18432, 64, 3};
		h->tx_prod = 1;
		return -EINTR;
	case 4:
		assert(d == 1000000 && signals == 1 && ring.tx_cons == 0);
		/* Discard a malformed descriptor and report new TX space. */
		tx->addr++;
		return 0;
	default:
		assert(waits == 6 && d == 250000000 && signals == 2);
		assert(ring.tx_bad == 1 && ring.tx_cons == 1);
		return -EIO;
	}
	memcpy((void *)b, &cookie, sizeof(cookie));
	return 1;
}

int main(void)
{
	interface.if_init = init;
	rump_host_dma_configure(4, dma, sizeof(dma), 0x100000);
	assert(rump_nic_serve(NULL, 4, sizeof(dma), 6, false) == EIO);
	assert(waits == 6);
	puts("nic wait: timers, legacy TX, notified TX, RX and idle passed");
	return 0;
}
