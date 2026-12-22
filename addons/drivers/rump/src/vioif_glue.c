/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * vioif proof for the rump host.  After the unmodified NetBSD vioif driver
 * has attached, this glue brings the interface up through the driver's own
 * if_init entry point, queues one ARP request on if_snd, runs the driver's
 * start routine, then services the device interrupt until the driver hands
 * the reply to if_input.  Nothing in the driver is patched.
 */

#include <rump_kpi.h>
#include <sys/mbuf.h>
#include <sys/intr.h>
#include <sys/workqueue.h>
#include <net/if.h>
#include <net/if_dl.h>
#include <net/if_ether.h>

#define ARP_FRAME_LENGTH 60
#define ARP_PROBE_SOURCE 0x0a00020fU	/* 10.0.2.15 */
#define ARP_PROBE_TARGET 0x0a000202U	/* 10.0.2.2 */
#define ARP_WAIT_LOOPS 250
#define ARP_WAIT_NS 10000000L

static void
put16(uint8_t *at, uint16_t value)
{
	at[0] = (uint8_t)(value >> 8);
	at[1] = (uint8_t)value;
}

static void
put32(uint8_t *at, uint32_t value)
{
	at[0] = (uint8_t)(value >> 24);
	at[1] = (uint8_t)(value >> 16);
	at[2] = (uint8_t)(value >> 8);
	at[3] = (uint8_t)value;
}

static struct mbuf *
build_arp(struct ifnet *ifp)
{
	const uint8_t *mac = CLLADDR(ifp->if_sadl);
	struct mbuf *m;
	uint8_t *frame;
	int i;

	m = rump_m_get(1, M_NOWAIT);
	if (m == NULL)
		return NULL;
	rump_m_clget(m);
	if ((m->m_flags & M_EXT) == 0) {
		m_freem(m);
		return NULL;
	}
	frame = m->m_data;
	memset(frame, 0, ARP_FRAME_LENGTH);
	for (i = 0; i < ETHER_ADDR_LEN; i++)
		frame[i] = 0xff;
	memcpy(frame + 6, mac, ETHER_ADDR_LEN);
	put16(frame + 12, ETHERTYPE_ARP);
	put16(frame + 14, 1);		/* hardware type: ethernet */
	put16(frame + 16, ETHERTYPE_IP);
	frame[18] = ETHER_ADDR_LEN;
	frame[19] = 4;
	put16(frame + 20, 1);		/* ARP request */
	memcpy(frame + 22, mac, ETHER_ADDR_LEN);
	put32(frame + 28, ARP_PROBE_SOURCE);
	put32(frame + 38, ARP_PROBE_TARGET);
	m->m_len = ARP_FRAME_LENGTH;
	m->m_pkthdr.len = ARP_FRAME_LENGTH;
	return m;
}

int
rump_vioif_prove(void)
{
	struct ifnet *ifp = rump_host_ifnet;
	struct mbuf *m;
	const struct rump_capture *capture;
	int loop, error;

	if (ifp == NULL) {
		rump_host_printf("rump-vioif: no interface attached\n");
		return 1;
	}
	rump_host_capture_clear();
	m = build_arp(ifp);
	if (m == NULL) {
		rump_host_printf("rump-vioif: arp frame allocation failed\n");
		return 1;
	}
	error = ifp->if_init(ifp);
	if (error != 0) {
		rump_host_printf("rump-vioif: if_init failed error=%d\n", error);
		m_freem(m);
		return 1;
	}
	rump_host_printf("rump-vioif: tx arp request len=%d\n",
	    ARP_FRAME_LENGTH);
	if (ifq_enqueue(ifp, m) != 0) {
		rump_host_printf("rump-vioif: tx queue rejected the frame\n");
		return 1;
	}
	ifp->if_start(ifp);
	for (loop = 0; loop < ARP_WAIT_LOOPS; loop++) {
		(void)rump_host_intr_wait((int)ARP_WAIT_NS);
		rump_host_softint_run();
		rump_host_workqueue_run();
		if (rump_host_capture_ready())
			break;
	}
	capture = rump_host_capture();
	if (!capture->valid) {
		rump_host_printf("rump-vioif: no reply after %d loops\n",
		    ARP_WAIT_LOOPS);
		return 1;
	}
	if (capture->ether_type != ETHERTYPE_ARP || capture->arp_opcode != 2) {
		rump_host_printf("rump-vioif: unexpected frame ethertype=0x%04x "
		    "op=%d\n", capture->ether_type, capture->arp_opcode);
		return 1;
	}
	if (capture->target != ARP_PROBE_SOURCE) {
		rump_host_printf("rump-vioif: reply target=0x%08x\n",
		    capture->target);
		return 1;
	}
	rump_host_printf("rump-vioif: arp reply sender=0x%08x target=0x%08x\n",
	    capture->sender, capture->target);
	rump_host_printf("rump-vioif: pass\n");
	return 0;
}
