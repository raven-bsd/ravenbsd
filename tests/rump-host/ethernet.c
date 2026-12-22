/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <assert.h>
#include <net/if_ether.h>
#include <raven_nic.h>

static uint8_t expected[1518];
static unsigned delivered, allocations, prints;
bool rump_host_trace;
void *kmem_zalloc(size_t n, int flags)
{
	(void)flags;
	allocations++;
	return calloc(1, n);
}
void kmem_free(void *p, size_t n) { (void)n; allocations--; free(p); }
void rump_host_printf(const char *fmt, ...) { (void)fmt; prints++; }
void rump_dma_cluster_free(void *p) { (void)p; abort(); }
void panic(const char *fmt, ...) { (void)fmt; abort(); }
void rump_nic_input(const void *frame, size_t length)
{
	assert(length == sizeof(expected));
	assert(memcmp(frame, expected, length) == 0);
	delivered++;
}
static struct mbuf *packet(size_t length)
{
	struct mbuf *head = NULL, **tail = &head;
	for (size_t offset = 0; offset < length;) {
		struct mbuf *m = rump_m_get(offset == 0, M_NOWAIT);
		assert(m);
		size_t n = MIN(length - offset, MHLEN);
		memset(m->m_data, 0x5a, n);
		m->m_len = n;
		*tail = m;
		tail = &m->m_next;
		offset += n;
	}
	head->m_pkthdr.len = length;
	return head;
}
int main(void)
{
	struct ifnet interface = {0};
	memset(expected, 0x5a, sizeof(expected));
	if_input(&interface, packet(1518));
	assert(delivered == 1 && allocations == 0);
	for (unsigned i = 0; i < 1024; i++)
		if_input(&interface, packet(1518));
	assert(delivered == 1025 && allocations == 0);
	assert(prints == 0);
	rump_host_trace = true;
	if_input(&interface, packet(1518));
	assert(delivered == 1026 && allocations == 0 && prints > 0);
	if_input(&interface, packet(1519));
	if_input(&interface, packet(13));
	assert(delivered == 1026 && allocations == 0);
	struct mbuf *arp = packet(sizeof(expected));
	expected[12] = ETHERTYPE_ARP >> 8;
	expected[13] = ETHERTYPE_ARP & 0xff;
	expected[20] = 0;
	expected[21] = 2;
	memcpy(arp->m_data, expected, 22);
	if_input(&interface, arp);
	assert(delivered == 1027 && allocations == 0);
	assert(rump_host_capture()->arp_opcode == 2);
	puts("ethernet: complete fragmented frame delivered; oversized and short frames rejected");
	return 0;
}
