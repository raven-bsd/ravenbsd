/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Mbuf implementation for the rump host.  The header allocator is the host
 * allocator; clusters come from the DMA window so bus_dmamap_load_mbuf can
 * translate every packet buffer it is given.
 */

#include <rump_kpi.h>
#include <sys/mbuf.h>

struct mbuf *
rump_m_get(int pkthdr, int how)
{
	struct mbuf *m;

	(void)how;
	m = kmem_zalloc(sizeof(*m), KM_SLEEP);
	if (m == NULL)
		return NULL;
	m->m_data = m->m_dat;
	m->m_len = 0;
	if (pkthdr) {
		m->m_flags = M_PKTHDR;
		m->m_pkthdr.len = 0;
	}
	return m;
}

void
rump_m_clget(struct mbuf *m)
{
	void *cluster;

	if (m == NULL || (m->m_flags & M_EXT) != 0)
		return;
	cluster = rump_dma_cluster_alloc();
	if (cluster == NULL)
		return;
	m->m_ext_buf = cluster;
	m->m_ext_size = MCLBYTES;
	m->m_data = cluster;
	m->m_flags |= M_EXT | M_EXT_CLUSTER;
}

struct mbuf *
m_free(struct mbuf *m)
{
	struct mbuf *next;

	if (m == NULL)
		return NULL;
	next = m->m_next;
	if ((m->m_flags & M_EXT) != 0 && m->m_ext_buf != NULL)
		rump_dma_cluster_free(m->m_ext_buf);
	kmem_free(m, sizeof(*m));
	return next;
}

struct mbuf *
m_getcl(int how, int type, int flags)
{
	struct mbuf *m = rump_m_get((flags & M_PKTHDR) != 0, how);
	if (m != NULL) {
		m->m_type = type;
		rump_m_clget(m);
		if ((m->m_flags & M_EXT) == 0) {
			m_free(m);
			return NULL;
		}
	}
	return m;
}

struct mbuf *
rump_m_getcl_tx(void)
{
	struct mbuf *m = rump_m_get(1, M_NOWAIT);
	if (m == NULL)
		return NULL;
	m->m_ext_buf = rump_dma_tx_cluster_alloc();
	if (m->m_ext_buf == NULL) {
		m_free(m);
		return NULL;
	}
	m->m_type = MT_DATA;
	m->m_ext_size = MCLBYTES;
	m->m_data = m->m_ext_buf;
	m->m_flags |= M_EXT | M_EXT_CLUSTER;
	return m;
}

void
m_freem(struct mbuf *m)
{
	while (m != NULL)
		m = m_free(m);
}

void
m_adj(struct mbuf *mp, int req_len)
{
	int len = req_len;
	struct mbuf *m = mp;
	int count;

	if (m == NULL || len == 0)
		return;
	if (len > 0) {
		while (m != NULL && len > 0) {
			if (m->m_len <= len) {
				len -= m->m_len;
				m->m_len = 0;
				m = m->m_next;
			} else {
				m->m_len -= len;
				m->m_data = (uint8_t *)m->m_data + len;
				len = 0;
			}
		}
		if ((mp->m_flags & M_PKTHDR) != 0)
			mp->m_pkthdr.len -= (req_len - len);
		return;
	}
	len = -len;
	count = m_length(mp);
	if (len >= count) {
		for (; m != NULL; m = m->m_next)
			m->m_len = 0;
		if ((mp->m_flags & M_PKTHDR) != 0)
			mp->m_pkthdr.len = 0;
		return;
	}
	count -= len;
	if ((mp->m_flags & M_PKTHDR) != 0)
		mp->m_pkthdr.len = count;
	for (; m != NULL; m = m->m_next) {
		if (m->m_len >= count) {
			m->m_len = count;
			for (m = m->m_next; m != NULL; m = m->m_next)
				m->m_len = 0;
			break;
		}
		count -= m->m_len;
	}
}

struct mbuf *
m_defrag(struct mbuf *m0, int how)
{
	struct mbuf *m, *copy;
	size_t total = 0;

	(void)how;
	if (m0 == NULL)
		return NULL;
	if (m0->m_next == NULL && (m0->m_flags & M_EXT) != 0)
		return m0;
	for (m = m0; m != NULL; m = m->m_next)
		total += (size_t)m->m_len;
	copy = rump_m_get(1, M_NOWAIT);
	if (copy == NULL)
		return NULL;
	rump_m_clget(copy);
	if ((copy->m_flags & M_EXT) == 0 || total > MCLBYTES) {
		m_freem(copy);
		return NULL;
	}
	copy->m_len = (int)total;
	copy->m_pkthdr.len = (int)total;
	{
		size_t at = 0;

		for (m = m0; m != NULL; m = m->m_next) {
			if (m->m_len > 0) {
				memcpy((uint8_t *)copy->m_data + at, m->m_data,
				    (size_t)m->m_len);
				at += (size_t)m->m_len;
			}
		}
	}
	copy->m_flags = (copy->m_flags & ~M_MCAST) |
	    (m0->m_flags & (M_MCAST | M_BCAST));
	copy->m_pkthdr.rcvif = m0->m_pkthdr.rcvif;
	m_freem(m0);
	return copy;
}

int
m_length(struct mbuf *m)
{
	int total = 0;

	for (; m != NULL; m = m->m_next)
		total += m->m_len;
	return total;
}

void
m_copydata(const struct mbuf *m, int offset, int length, void *destination)
{
	uint8_t *out = destination;

	while (m != NULL && length > 0) {
		int take;

		if (offset >= m->m_len) {
			offset -= m->m_len;
			m = m->m_next;
			continue;
		}
		take = m->m_len - offset;
		if (take > length)
			take = length;
		memcpy(out, (const uint8_t *)m->m_data + offset, (size_t)take);
		out += take;
		length -= take;
		offset = 0;
		m = m->m_next;
	}
}

struct mbuf *
m_pullup(struct mbuf *m, int length)
{
	(void)length;
	return m;
}
