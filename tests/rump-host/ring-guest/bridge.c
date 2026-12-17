/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_nic_ring.h>
#include <errno.h>
#include <string.h>

static struct raven_nic_ring ring;
static unsigned sent;
void fixture_init(void *memory) { raven_nic_ring_init(&ring, memory); }
int fixture_receive(const void *frame, size_t len)
{
	return raven_nic_ring_receive(&ring, frame, len);
}
static int send_frame(void *expected, const void *frame, size_t len)
{
	if (len != 64 || memcmp(frame, expected, 64))
		return EIO;
	sent++;
	return 0;
}
int fixture_transmit(const void *expected)
{
	sent = 0;
	int error = raven_nic_ring_transmit(&ring, send_frame, (void *)expected);
	return error ? error : sent == 1 ? 0 : EIO;
}
