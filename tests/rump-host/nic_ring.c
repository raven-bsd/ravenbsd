/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_nic_ring.h>
#include <assert.h>
#include <errno.h>
#include <string.h>
#include <stdio.h>
static uint8_t memory[RUMP_NIC_RING_LEN] __attribute__((aligned(8)));
static uint8_t frame[1518];
static int sent, busy;
static int transmit(void *arg, const void *bytes, size_t n)
{
	assert(arg == frame && n == sizeof(frame));
	assert(memcmp(bytes, frame, n) == 0);
	if (busy)
		return ENOBUFS;
	sent++;
	return 0;
}
int main(void)
{
	struct raven_nic_ring ring;
	struct raven_nic_header *h = (void *)memory;
	struct raven_nic_desc *rx = (void *)(memory + 56);
	struct raven_nic_desc *tx = rx + 8;
	memset(frame, 0x5a, sizeof(frame));
	raven_nic_ring_init(&ring, memory);
	for (int i = 0; i < 8; i++)
		assert(raven_nic_ring_receive(&ring, frame, sizeof(frame)) == 0);
	assert(raven_nic_ring_receive(&ring, frame, sizeof(frame)) == ENOBUFS);
	assert(h->rx_prod == 8 && ring.rx_drops == 1);
	assert(rx[0].len == sizeof(frame) && rx[0].flags == 3);
	assert(memcmp(memory + rx[0].addr, frame, sizeof(frame)) == 0);
	h->rx_cons = 8;
	assert(raven_nic_ring_receive(&ring, frame, sizeof(frame)) == 0);
	assert(h->rx_prod == 9);
	tx[0] = (struct raven_nic_desc){2048 + 8 * 2048, sizeof(frame), 3};
	memcpy(memory + tx[0].addr, frame, sizeof(frame));
	h->tx_prod = 1;
	busy = 1;
	assert(raven_nic_ring_transmit(&ring, transmit, frame) == 0);
	assert(h->tx_cons == 0);
	busy = 0;
	assert(raven_nic_ring_transmit(&ring, transmit, frame) == 0);
	assert(sent == 1 && h->tx_cons == 1);
	/* No descriptor-controlled address may escape the TX pool. */
	const struct raven_nic_desc bad[] = {
		{UINT64_MAX, 1518, 3}, {2048, 1518, 3},
		{18432, 2049, 3}, {18433, 1518, 3}, {18432, 1518, 11},
	};
	for (unsigned i = 0; i < sizeof(bad) / sizeof(*bad); i++) {
		tx[h->tx_prod % 8] = bad[i];
		h->tx_prod++;
		assert(raven_nic_ring_transmit(&ring, transmit, frame) == 0);
	}
	assert(sent == 1 && ring.tx_bad == 5 && h->tx_cons == 6);
	/* Fill every advertised TX slot while the RX buffers remain owned by RX. */
	assert(h->pool_len / RUMP_NIC_BUFFER_SIZE >= h->rx_count + h->tx_count);
	for (unsigned i = 0; i < h->tx_count; i++) {
		size_t addr = h->pool_offset + (h->rx_count + i) * RUMP_NIC_BUFFER_SIZE;
		assert(addr + sizeof(frame) <= sizeof(memory));
		memcpy(memory + addr, frame, sizeof(frame));
		tx[h->tx_prod++ % 8] = (struct raven_nic_desc){addr, sizeof(frame), 3};
	}
	busy = 1;
	assert(raven_nic_ring_transmit(&ring, transmit, frame) == 0);
	assert(h->tx_cons == 6);
	busy = 0;
	assert(raven_nic_ring_transmit(&ring, transmit, frame) == 0);
	assert(sent == 9 && h->tx_cons == h->tx_prod && ring.tx_bad == 5);
	h->tx_prod = h->tx_cons + 9;
	assert(raven_nic_ring_transmit(&ring, transmit, frame) == EPROTO);
	h->pool_offset = 0;
	assert(raven_nic_ring_receive(&ring, frame, sizeof(frame)) == EPROTO);
	puts("nic ring: full frames, capacity, backpressure, malformed descriptors passed");
	return 0;
}
