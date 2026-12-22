/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Mbuf subset for the rump host.  The header keeps the NetBSD field names
 * the drivers use; the data storage is the host's own allocator, and the
 * cluster pool is carved from the DMA window so every packet buffer a
 * driver maps is device-visible.
 */

#ifndef _RUMP_SYS_MBUF_H_
#define _RUMP_SYS_MBUF_H_

#include <rump_kpi.h>
#include <sys/param.h>

#define MSIZE		256
#define MHLEN		192
#define MLEN		240
#define MCLBYTES	2048
#define MCLSHIFT	11
#define MCLOFSET	(MCLBYTES - 1)
#define M_MINOFF	32

#define M_EXT		0x0001
#define M_PKTHDR	0x0002
#define M_MCAST		0x0004
#define M_BCAST		0x0008
#define M_EOR		0x0010
#define M_EXT_CLUSTER	0x0100

#define MT_DATA		1
#define M_DONTWAIT	1
#define M_NOWAIT	1
#define M_WAITOK	0
#define M_GETWAIT	0

#define MCLGET_MASK	(M_EXT | M_EXT_CLUSTER)

struct ifnet;

struct m_hdr {
	struct mbuf *mh_next;
	struct mbuf *mh_nextpkt;
	void *mh_data;
	int mh_len;
	int mh_flags;
	int mh_type;
};

struct m_ext {
	void *ext_buf;
	int ext_size;
};

struct mbuf {
	struct m_hdr m_hdr;
	struct {
		int len;
		struct ifnet *rcvif;
		uint32_t csum_data;
		void *ctx;
	} m_pkthdr;
	struct m_ext m_ext;
	const void *m_mowner;
	uint8_t m_dat[MSIZE];
};

#define m_next		m_hdr.mh_next
#define m_nextpkt	m_hdr.mh_nextpkt
#define m_data		m_hdr.mh_data
#define m_len		m_hdr.mh_len
#define m_flags		m_hdr.mh_flags
#define m_type		m_hdr.mh_type
#define m_ext_buf	m_ext.ext_buf
#define m_ext_size	m_ext.ext_size

struct mbuf *rump_m_get(int pkthdr, int how);
struct mbuf *m_getcl(int, int, int);
struct mbuf *rump_m_getcl_tx(void);
void rump_m_clget(struct mbuf *m);
struct mbuf *m_free(struct mbuf *);
void m_freem(struct mbuf *);
void m_adj(struct mbuf *, int);
struct mbuf *m_defrag(struct mbuf *, int);
int m_length(struct mbuf *);
void m_copydata(const struct mbuf *, int, int, void *);
struct mbuf *m_pullup(struct mbuf *, int);

#define MGETHDR(m, how, type) do { \
	(m) = rump_m_get(1, (how)); \
	if ((m) != NULL) \
		(m)->m_type = (type); \
} while (0)
#define MGET(m, how, type) do { \
	(m) = rump_m_get(0, (how)); \
	if ((m) != NULL) \
		(m)->m_type = (type); \
} while (0)
#define MCLGET(m, how) do { (void)(how); rump_m_clget((m)); } while (0)
#define MCLAIM(m, mo) ((m)->m_mowner = (void *)(mo))
#define m_set_rcvif(m, ifp) ((m)->m_pkthdr.rcvif = (ifp))
#define MCLISPKTHDR(m) (((m)->m_flags & M_PKTHDR) != 0)

#endif /* _RUMP_SYS_MBUF_H_ */
