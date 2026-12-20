/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RAVEN_NIC_RING_H
#define RAVEN_NIC_RING_H
#include <stddef.h>
#include <stdint.h>
#define RUMP_NIC_RING_COUNT 8
#define RUMP_NIC_POOL_OFFSET 2048
#define RUMP_NIC_BUFFER_SIZE 2048
/* One buffer per descriptor unless the DMA grant requires a smaller pool. */
#ifndef RUMP_NIC_TX_BUFFERS
#define RUMP_NIC_TX_BUFFERS RUMP_NIC_RING_COUNT
#endif
#define RUMP_NIC_POOL_LEN \
	((RUMP_NIC_RING_COUNT + RUMP_NIC_TX_BUFFERS) * RUMP_NIC_BUFFER_SIZE)
#define RUMP_NIC_RING_LEN (RUMP_NIC_POOL_OFFSET + RUMP_NIC_POOL_LEN)
/* Wire layout: crates/raven-proto-net/src/ring.rs. */
struct raven_nic_header {
	uint8_t magic[8];
	uint16_t version, header_len, rx_count, tx_count;
	uint32_t rx_prod, rx_cons, tx_prod, tx_cons;
	uint64_t rx_doorbell, tx_doorbell;
	uint32_t pool_offset, pool_len;
};
struct raven_nic_desc { uint64_t addr; uint32_t len, flags; };
struct raven_nic_ring {
	uint8_t *memory;
	uint32_t rx_prod, tx_cons;
	uint64_t rx_drops, tx_bad;
};
void raven_nic_ring_init(struct raven_nic_ring *, void *);
int raven_nic_ring_receive(struct raven_nic_ring *, const void *, size_t);
int raven_nic_ring_transmit(struct raven_nic_ring *,
    int (*)(void *, const void *, size_t), void *);
#endif
