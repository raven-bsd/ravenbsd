/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_nic_ring.h>
#include <errno.h>
#include <string.h>

_Static_assert(sizeof(struct raven_nic_header) == 56, "ring header ABI");
_Static_assert(sizeof(struct raven_nic_desc) == 16, "descriptor ABI");
_Static_assert(offsetof(struct raven_nic_header, rx_prod) == 16, "index ABI");
_Static_assert(offsetof(struct raven_nic_header, pool_offset) == 48, "pool ABI");

static int
valid(struct raven_nic_ring *ring)
{
	struct raven_nic_header h;
	memcpy(&h, ring->memory, sizeof(h));
	return memcmp(h.magic, "RAVENNET", 8) == 0 &&
	    h.version == 1 && h.header_len == sizeof(h) &&
	    h.rx_count == 8 && h.tx_count == 8 && h.pool_offset == 2048 &&
	    h.pool_len == RUMP_NIC_RING_LEN - 2048 &&
	    h.rx_prod == ring->rx_prod && h.tx_cons == ring->tx_cons;
}

void
raven_nic_ring_init(struct raven_nic_ring *ring, void *memory)
{
	memset(memory, 0, RUMP_NIC_RING_LEN);
	memset(ring, 0, sizeof(*ring));
	ring->memory = memory;
	struct raven_nic_header *h = memory;
	memcpy(h->magic, "RAVENNET", 8);
	h->version = 1;
	h->header_len = sizeof(*h);
	h->rx_count = h->tx_count = 8;
	h->pool_offset = 2048;
	h->pool_len = RUMP_NIC_RING_LEN - 2048;
}

int
raven_nic_ring_receive(struct raven_nic_ring *ring, const void *frame, size_t n)
{
	struct raven_nic_header *h = (void *)ring->memory;
	if (!valid(ring))
		return EPROTO;
	if (n < 14 || n > 1518)
		return EMSGSIZE;
	uint32_t cons = __atomic_load_n(&h->rx_cons, __ATOMIC_ACQUIRE);
	uint32_t count = ring->rx_prod - cons;
	if (count > 8)
		return EPROTO;
	if (count == 8) {
		ring->rx_drops++;
		return ENOBUFS;
	}
	unsigned slot = ring->rx_prod % 8;
	struct raven_nic_desc desc = {2048 + slot * 2048, n, 3};
	memcpy(ring->memory + desc.addr, frame, n);
	memcpy(ring->memory + 56 + slot * sizeof(desc), &desc, sizeof(desc));
	__atomic_store_n(&h->rx_prod, ++ring->rx_prod, __ATOMIC_RELEASE);
	return 0;
}

int
raven_nic_ring_transmit(struct raven_nic_ring *ring,
    int (*send)(void *, const void *, size_t), void *context)
{
	struct raven_nic_header *h = (void *)ring->memory;
	if (!valid(ring))
		return EPROTO;
	uint32_t prod = __atomic_load_n(&h->tx_prod, __ATOMIC_ACQUIRE);
	uint32_t count = prod - ring->tx_cons;
	if (count > 8)
		return EPROTO;
	while (count--) {
		struct raven_nic_desc desc;
		memcpy(&desc, ring->memory + 56 + 8 * 16 +
		    (ring->tx_cons % 8) * 16, sizeof(desc));
		if (desc.addr < 2048 + 8 * 2048 ||
		    desc.addr > RUMP_NIC_RING_LEN - 2048 ||
		    desc.addr % 2048 || desc.len < 14 || desc.len > 1518 ||
		    desc.flags != 3) {
			ring->tx_bad++;
		} else {
			/* Snapshot into private storage before the peer can reuse it. */
			uint8_t frame[1518];
			memcpy(frame, ring->memory + desc.addr, desc.len);
			int error = send(context, frame, desc.len);
			if (error == ENOBUFS)
				break;
			if (error)
				return error;
		}
		__atomic_store_n(&h->tx_cons, ++ring->tx_cons, __ATOMIC_RELEASE);
	}
	return 0;
}
