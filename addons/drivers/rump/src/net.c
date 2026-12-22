/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Ethernet/ifnet glue for the rump host.  The driver attaches a real ifnet
 * with its MAC address and queues; transmitted frames leave through the
 * driver's own start routine, and a received frame terminates in the host
 * capture rather than a protocol stack.  This is the rump driver-host
 * boundary, not a replacement for the OS stack.
 */

#include <rump_kpi.h>
#include <sys/mbuf.h>
#include <net/if.h>
#include <net/if_dl.h>
#include <net/if_ether.h>
#include <net/if_media.h>
#include <net/bpf.h>
#include <sys/sockio.h>
#include <sys/intr.h>
#include <raven_nic.h>

static struct rump_capture captured;
static unsigned int bpf_taps;
struct ifnet *rump_host_ifnet;

void
rump_host_capture_clear(void)
{
	memset(&captured, 0, sizeof(captured));
}

int
rump_host_capture_ready(void)
{
	return captured.valid != 0;
}

const struct rump_capture *
rump_host_capture(void)
{
	return &captured;
}

void
if_attach(struct ifnet *ifp)
{
	mutex_init(&ifp->if_ioctl_lock, MUTEX_DEFAULT, IPL_NONE);
	ifp->if_snd.ifq_head = NULL;
	ifp->if_snd.ifq_tail = NULL;
	ifp->if_snd.ifq_len = 0;
	ifp->if_snd.ifq_maxlen = 256;
	if (ifp->if_mtu == 0)
		ifp->if_mtu = ETHER_MTU;
}

void
ether_ifattach(struct ifnet *ifp, const uint8_t *mac)
{
	static const uint8_t broadcast[6] = {255, 255, 255, 255, 255, 255};
	struct sockaddr_dl *sdl;

	sdl = kmem_zalloc(sizeof(*sdl), KM_SLEEP);
	if (sdl == NULL)
		panic("ether_ifattach: link address allocation failed");
	sdl->sdl_len = sizeof(*sdl);
	sdl->sdl_family = AF_LINK;
	sdl->sdl_type = IFT_ETHER;
	sdl->sdl_alen = ETHER_ADDR_LEN;
	memcpy(LLADDR(sdl), mac, ETHER_ADDR_LEN);
	ifp->if_sadl = sdl;
	ifp->if_broadcastaddr = broadcast;
	ifp->if_type = IFT_ETHER;
	ifp->if_addrlen = ETHER_ADDR_LEN;
	ifp->if_hdrlen = ETHER_HDR_LEN;
	ifp->if_mtu = ETHER_MTU;
	ifp->if_baudrate = 1000000000UL;
	rump_host_ifnet = ifp;
}

void
ether_set_ifflags_cb(struct ethercom *ec, int (*callback)(struct ethercom *))
{
	ec->ec_ifflags_cb = callback;
}

const char *
ether_sprintf(const uint8_t *mac)
{
	static char buffer[18];

	snprintf(buffer, sizeof(buffer), "%02x:%02x:%02x:%02x:%02x:%02x",
	    mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
	return buffer;
}

int
ether_ioctl(struct ifnet *ifp, u_long command, void *data)
{
	(void)data;

	switch (command) {
	case SIOCSIFFLAGS:
		if ((ifp->if_flags & IFF_UP) != 0) {
			if ((ifp->if_flags & IFF_RUNNING) == 0 &&
			    ifp->if_init != NULL)
				return ifp->if_init(ifp);
		} else if ((ifp->if_flags & IFF_RUNNING) != 0 &&
		    ifp->if_stop != NULL) {
			ifp->if_stop(ifp, 1);
		}
		return 0;
	case SIOCADDMULTI:
	case SIOCDELMULTI:
	case SIOCSIFMEDIA:
	case SIOCGIFMEDIA:
	case SIOCSIFMTU:
	case SIOCGIFMTU:
		return 0;
	default:
		return ENOTTY;
	}
}

void
if_link_state_change(struct ifnet *ifp, int state)
{
	const char *name = state == LINK_STATE_UP ? "up" :
	    state == LINK_STATE_DOWN ? "down" : "unknown";

	ifp->if_link_state = state;
	rump_host_printf("%s: link state %s\n", ifp->if_xname, name);
}

static void
deferred_start(void *arg)
{
	struct ifnet *ifp = arg;
	if (ifp->if_start != NULL && (ifp->if_flags & IFF_RUNNING))
		ifp->if_start(ifp);
}

void
if_deferred_start_init(struct ifnet *ifp, void *callback)
{
	struct ifpercpuq *queue;

	(void)callback;
	queue = kmem_zalloc(sizeof(*queue), KM_SLEEP);
	if (queue == NULL)
		panic("if_deferred_start_init: queue allocation failed");
	queue->ifp = ifp;
	ifp->if_percpuq = queue;
	ifp->if_deferred_start = softint_establish(SOFTINT_NET,
	    deferred_start, ifp);
	if (ifp->if_deferred_start == NULL)
		panic("if_deferred_start_init: softint allocation failed");
}

void
if_schedule_deferred_start(struct ifnet *ifp)
{
	softint_schedule(ifp->if_deferred_start);
}

int
if_percpuq_enqueue(struct ifpercpuq *queue, struct mbuf *m)
{
	if (queue == NULL || queue->ifp == NULL) {
		m_freem(m);
		return EINVAL;
	}
	if_input(queue->ifp, m);
	return 0;
}

int
ifq_enqueue(struct ifnet *ifp, struct mbuf *m)
{
	struct ifqueue *queue = &ifp->if_snd;

	if (queue->ifq_len >= queue->ifq_maxlen) {
		m_freem(m);
		return ENOBUFS;
	}
	m->m_nextpkt = NULL;
	if (queue->ifq_tail != NULL)
		queue->ifq_tail->m_nextpkt = m;
	else
		queue->ifq_head = m;
	queue->ifq_tail = m;
	queue->ifq_len++;
	return 0;
}

/*
 * The receive boundary.  The frame is recorded with its ethertype and, for
 * ARP, the operation and protocol addresses; the qtest asserts this exact
 * frame came back from the device through the driver.
 */
void
if_input(struct ifnet *ifp, struct mbuf *m)
{
	uint8_t frame[1518];
	int length;

	length = m_length(m);
	memset(frame, 0, sizeof(frame));
	if (length < ETHER_HDR_LEN || length > (int)sizeof(frame)) {
		if_statinc(ifp, if_ierrors);
		m_freem(m);
		return;
	}
	m_copydata(m, 0, length, frame);
	rump_nic_input(frame, length);
	captured.valid = 1;
	captured.length = (size_t)length;
	if (length >= ETHER_HDR_LEN) {
		captured.ether_type =
		    ((uint16_t)frame[12] << 8) | frame[13];
		memcpy(captured.source, frame + 6, ETHER_ADDR_LEN);
	}
	if (captured.ether_type == ETHERTYPE_ARP && length >= 42) {
		captured.arp_opcode = ((int)frame[20] << 8) | frame[21];
		captured.sender = ((uint32_t)frame[28] << 24) |
		    ((uint32_t)frame[29] << 16) |
		    ((uint32_t)frame[30] << 8) | frame[31];
		captured.target = ((uint32_t)frame[38] << 24) |
		    ((uint32_t)frame[39] << 16) |
		    ((uint32_t)frame[40] << 8) | frame[41];
	}
	if (rump_host_trace) {
		rump_host_printf("rump-vioif: rx %s len=%d ethertype=0x%04x",
		    ifp->if_xname, length, captured.ether_type);
		if (captured.ether_type == ETHERTYPE_ARP) {
			rump_host_printf(" op=%d src=%s sender=0x%08x target=0x%08x",
			    captured.arp_opcode, ether_sprintf(captured.source),
			    captured.sender, captured.target);
		}
		rump_host_printf("\n");
	}
	m_freem(m);
}

void
bpf_mtap(struct ifnet *ifp, struct mbuf *m, u_int direction)
{
	(void)ifp;
	(void)m;
	(void)direction;
	bpf_taps++;
}
