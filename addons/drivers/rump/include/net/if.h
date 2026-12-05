/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Network interface subset for the rump host.  The driver's ifnet entry
 * points and queue are real; the receive path terminates at the host's
 * capture hook instead of a full protocol stack.
 */

#ifndef _RUMP_NET_IF_H_
#define _RUMP_NET_IF_H_

#include <rump_kpi.h>
#include <sys/param.h>
#include <sys/mbuf.h>

#define IFNAMSIZ	16
#define IFQ_MAXLEN	256

#define IFF_UP		0x0001
#define IFF_BROADCAST	0x0002
#define IFF_DEBUG	0x0004
#define IFF_LOOPBACK	0x0008
#define IFF_POINTOPOINT	0x0010
#define IFF_RUNNING	0x0040
#define IFF_NOARP	0x0080
#define IFF_PROMISC	0x0100
#define IFF_ALLMULTI	0x0200
#define IFF_SIMPLEX	0x0800
#define IFF_MULTICAST	0x8000

#define IFEF_MPSAFE	0x0001

#define LINK_STATE_UNKNOWN	0
#define LINK_STATE_DOWN		1
#define LINK_STATE_UP		2

#define IFT_ETHER	0x06

struct sockaddr_dl;

struct ifpercpuq {
	struct ifnet *ifp;
};

struct ifqueue {
	struct mbuf *ifq_head;
	struct mbuf *ifq_tail;
	int ifq_len;
	int ifq_maxlen;
};

struct ifnet {
	char if_xname[IFNAMSIZ];
	void *if_softc;
	int if_flags;
	int if_extflags;
	int if_timer;
	int if_type;
	int if_addrlen;
	int if_hdrlen;
	int if_mtu;
	u_long if_baudrate;
	int if_capabilities;
	struct ifqueue if_snd;
	struct sockaddr_dl *if_sadl;
	void *if_percpuq;
	u_long if_obytes;
	u_long if_omcasts;
	u_long if_ipackets;
	u_long if_opackets;
	u_long if_ierrors;
	u_long if_oerrors;
	u_long if_oqdrops;
	int (*if_init)(struct ifnet *);
	void (*if_stop)(struct ifnet *, int);
	void (*if_start)(struct ifnet *);
	int (*if_transmit)(struct ifnet *, struct mbuf *);
	int (*if_ioctl)(struct ifnet *, u_long, void *);
	void (*if_watchdog)(struct ifnet *);
};

#define IFQ_SET_MAXLEN(q, len) ((q)->ifq_maxlen = (len))
#define IFQ_SET_READY(q) ((void)(q))
#define IFQ_IS_EMPTY(q) ((q)->ifq_head == NULL)
#define IFQ_DEQUEUE(q, m) do { \
	(m) = (q)->ifq_head; \
	if ((m) != NULL) { \
		(q)->ifq_head = (m)->m_nextpkt; \
		if ((q)->ifq_head == NULL) \
			(q)->ifq_tail = NULL; \
		(q)->ifq_len--; \
		(m)->m_nextpkt = NULL; \
	} \
} while (0)

void if_attach(struct ifnet *);
void if_input(struct ifnet *, struct mbuf *);
void if_link_state_change(struct ifnet *, int);
void if_deferred_start_init(struct ifnet *, void *);
void if_schedule_deferred_start(struct ifnet *);
int if_percpuq_enqueue(struct ifpercpuq *, struct mbuf *);
int ifq_enqueue(struct ifnet *, struct mbuf *);
typedef int if_stat_ref_t;
typedef int net_stat_ref_t;
#define IF_STAT_GETREF(ifp) 0
#define IF_STAT_PUTREF(ifp) ((void)0)
#define if_statinc(ifp, field) ((ifp)->field++)
#define if_statadd(ifp, field, value) ((ifp)->field += (value))
#define if_statinc_ref(ifp, ref, field) \
	do { (void)(ref); (ifp)->field++; } while (0)
#define if_statadd_ref(ifp, ref, field, value) \
	do { (void)(ref); (ifp)->field += (value); } while (0)

static __inline int
if_is_mpsafe(struct ifnet *ifp)
{
	return (ifp->if_extflags & IFEF_MPSAFE) != 0;
}

#endif /* _RUMP_NET_IF_H_ */
