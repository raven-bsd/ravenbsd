/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <assert.h>
#include <raven_nic_ring.h>
#include <sys/callout.h>
#include <sys/bus.h>
#include <sys/mbuf.h>
#include <sys/kernel.h>

static uint64_t now;
static unsigned calls, prints, syncs;
bool rump_host_trace;
static callout_t timer, cancelled;
void getmicrouptime(struct timeval *tv)
{
	tv->tv_sec = now / 1000000;
	tv->tv_usec = now % 1000000;
}
void panic(const char *fmt, ...) { (void)fmt; abort(); }
void *kmem_alloc(size_t n, int flags) { (void)flags; return malloc(n); }
void *kmem_zalloc(size_t n, int flags) { (void)flags; return calloc(1, n); }
void kmem_free(void *p, size_t n) { (void)n; free(p); }
bool mutex_owned(kmutex_t *m) { (void)m; return true; }
void rump_host_printf(const char *fmt, ...) { (void)fmt; prints++; }
int rump_host_dma_sync(int h, uint64_t o, uint64_t n, int op)
{
	(void)h; (void)o; (void)n; (void)op; syncs++; return 0;
}
static void fire(void *arg)
{
	assert(arg == &timer);
	assert(callout_invoking(&timer));
	calls++;
	if (calls == 1) {
		callout_schedule(&timer, 2);
		callout_destroy(&cancelled);
	}
}
static void forbidden(void *arg) { (void)arg; abort(); }

int main(void)
{
	callout_init(&timer, 0);
	callout_init(&cancelled, 0);
	callout_reset(&timer, 10, fire, &timer);
	callout_reset(&cancelled, 11, forbidden, NULL);
	assert(rump_host_callout_wait_ns(1000000) == 1000000);
	now = 9999;
	assert(rump_host_callout_wait_ns(50000000) == 1000);
	rump_host_callout_run();
	assert(calls == 0);
	now = 10000;
	assert(rump_host_callout_wait_ns(50000000) == 1);
	rump_host_callout_run();
	assert(calls == 1 && callout_pending(&timer));
	assert(rump_host_callout_wait_ns(50000000) == 2000000);
	now = 12000;
	rump_host_callout_run();
	assert(calls == 2 && callout_expired(&timer));
	assert(rump_host_callout_wait_ns(50000000) == 50000000);
	assert(callout_stop(&timer));
	assert(!callout_active(&timer));
	callout_schedule(&timer, 1);
	assert(!callout_halt(&timer, NULL));
	now = 20000;
	rump_host_callout_run();
	assert(calls == 2);
	callout_destroy(&timer);

	/* GENET owns 256 RX clusters; refilling RX also needs a spare. */
	void *memory = calloc(1, 2 * 1024 * 1024);
	void *packets[1024];
	assert(memory);
	rump_host_dma_configure(4, memory, 2 * 1024 * 1024, 0x100000);
	for (unsigned i = 0; i < 1024; i++) {
		packets[i] = rump_dma_cluster_alloc();
		assert(packets[i]);
		uint64_t bus;
		assert(rump_dma_in_window(packets[i], MCLBYTES, &bus));
		assert(bus >= 0x100000 && bus < 0x300000);
	}
	assert(rump_dma_cluster_alloc() == NULL);
	rump_dma_cluster_free(packets[100]);
	assert(rump_dma_cluster_alloc() == packets[100]);
	for (unsigned i = 0; i < 1024; i++)
		rump_dma_cluster_free(packets[i]);
	for (unsigned i = 0; i < 8; i++)
		packets[i] = rump_dma_cluster_alloc();
	bus_dma_segment_t segment;
	int segments;
	assert(bus_dmamem_alloc(NULL, 2 * 1024 * 1024 - 7 * MCLBYTES,
	    1, 0, &segment, 1, &segments, 0) == ENOMEM);
	for (unsigned i = 0; i < 8; i++)
		rump_dma_cluster_free(packets[i]);
	assert(rump_dma_reserve_tx(RUMP_NIC_RING_COUNT) == 0);
	for (unsigned i = 0; i < 1024 - RUMP_NIC_RING_COUNT; i++) {
		packets[i] = rump_dma_cluster_alloc();
		assert(packets[i]);
	}
	assert(rump_dma_cluster_alloc() == NULL);
	void *tx[RUMP_NIC_RING_COUNT];
	for (unsigned i = 0; i < RUMP_NIC_RING_COUNT; i++) {
		tx[i] = rump_dma_tx_cluster_alloc();
		assert(tx[i]);
	}
	assert(rump_dma_tx_cluster_alloc() == NULL);
	rump_dma_cluster_free(tx[0]);
	assert(rump_dma_cluster_alloc() == NULL);
	assert(rump_dma_tx_cluster_alloc() == tx[0]);
	bus_dmamap_t map;
	bus_dma_tag_t tag;
	assert(bus_dma_tag_create(NULL, 1, 0, 0, BUS_SPACE_MAXADDR, NULL, NULL,
	    MCLBYTES, 1, MCLBYTES, 0, NULL, NULL, &tag) == 0);
	assert(bus_dmamap_create(tag, MCLBYTES, 1, MCLBYTES, 0, 0, &map) == 0);
	assert(bus_dmamap_load(tag, map, tx[0], MCLBYTES, NULL, 0) == 0);
	for (unsigned i = 0; i < 1024; i++)
		bus_dmamap_sync(NULL, map, 0, MCLBYTES, BUS_DMASYNC_POSTREAD);
	assert(syncs == 1024);
	assert(prints == 0);
	rump_host_trace = true;
	bus_dmamap_sync(NULL, map, 0, MCLBYTES, BUS_DMASYNC_POSTREAD);
	assert(syncs == 1025 && prints == 1);
	bus_dmamap_destroy(NULL, map);
	bus_dma_tag_destroy(tag);
	free(memory);
	puts("runtime: timers, cancellation, DMA capacity/exhaustion/reuse passed");
	return 0;
}
