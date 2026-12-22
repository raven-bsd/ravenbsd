/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_NET_IF_H_
#define _RUMP_BWFM_NET_IF_H_

#include_next <net/if.h>

#ifndef IF_QFULL
#define IF_QFULL(ifq)	((ifq)->ifq_len >= (ifq)->ifq_maxlen)
#define IF_DROP(ifq)	((ifq)->ifq_drops++)
#define IF_ENQUEUE(ifq, m) do { \
	(m)->m_nextpkt = NULL; \
	if ((ifq)->ifq_tail == NULL) \
		(ifq)->ifq_head = (m); \
	else \
		(ifq)->ifq_tail->m_nextpkt = (m); \
	(ifq)->ifq_tail = (m); \
	(ifq)->ifq_len++; \
} while (0)
#define IF_PREPEND(ifq, m) do { \
	(m)->m_nextpkt = (ifq)->ifq_head; \
	if ((ifq)->ifq_tail == NULL) \
		(ifq)->ifq_tail = (m); \
	(ifq)->ifq_head = (m); \
	(ifq)->ifq_len++; \
} while (0)
#define IF_DEQUEUE(ifq, m) do { \
	(m) = (ifq)->ifq_head; \
	if ((m) != NULL) { \
		if (((ifq)->ifq_head = (m)->m_nextpkt) == NULL) \
			(ifq)->ifq_tail = NULL; \
		(m)->m_nextpkt = NULL; \
		(ifq)->ifq_len--; \
	} \
} while (0)
#define IF_POLL(ifq, m)	((m) = (ifq)->ifq_head)
#define IF_PURGE(ifq) do { \
	struct mbuf *__m0; \
	for (;;) { \
		IF_DEQUEUE((ifq), __m0); \
		if (__m0 == NULL) \
			break; \
		m_freem(__m0); \
	} \
} while (0)
#define IFQ_ENQUEUE(ifq, m, err) do { \
	if (IF_QFULL(ifq)) { \
		IF_DROP(ifq); \
		m_freem(m); \
		(err) = ENOBUFS; \
	} else { \
		IF_ENQUEUE((ifq), (m)); \
		(err) = 0; \
	} \
} while (0)
#endif

void if_initialize(struct ifnet *);
void if_register(struct ifnet *);
void if_detach(struct ifnet *);
struct ifpercpuq *if_percpuq_create(struct ifnet *);
void if_start_lock(struct ifnet *);
int ifioctl_common(struct ifnet *, u_long, void *);
int vlan_has_tag(struct mbuf *);
uint16_t vlan_get_tag(struct mbuf *);
int vlan_set_tag(struct mbuf *, uint16_t);
void rt_ieee80211msg(struct ifnet *, int, void *, size_t);

#endif /* _RUMP_BWFM_NET_IF_H_ */
