/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_MBUF_H_
#define _RUMP_BWFM_SYS_MBUF_H_

#include_next <sys/mbuf.h>

#ifndef mtod
#define mtod(m, t)	((t)((m)->m_data))
#endif
#ifndef M_LINK0
#define M_LINK0		0x1000
#define M_LINK1		0x2000
#define M_LINK2		0x4000
#define M_LINK3		0x8000
#define M_LINK4		0x10000
#define M_LINK5		0x20000
#define M_LINK6		0x40000
#define M_LINK7		0x80000
#endif
#ifndef M_COPYALL
#define M_COPYALL	(-1)
#endif
#ifndef M_AUTHIPHDR
#define M_AUTHIPHDR	0x0040
#define M_DECRYPTED	0x0080
#define M_COMP		0x0200
#endif
#ifndef M_PREPEND
#define M_PREPEND(m, plen, how) do { (m) = m_prepend((m), (plen), (how)); } while (0)
#endif
#ifndef MT_HEADER
#define MT_HEADER	2
#endif
#ifndef MT_CONTROL
#define MT_CONTROL	6
#endif
#ifndef M_HASFCS
#define M_HASFCS	0x0400
#endif
#ifndef M_PROTO1
#define M_PROTO1	0x00000008
#endif
#ifndef M_GETCTX
#define M_GETCTX(m, t)	((t)((m)->m_pkthdr.ctx))
#define M_SETCTX(m, c)	((m)->m_pkthdr.ctx = (void *)(c))
#endif
#ifndef MBUFQ_INIT
#define MBUFQ_HEAD(name) \
struct name { \
	struct mbuf *mq_head; \
	struct mbuf *mq_tail; \
	int mq_len; \
}
struct mbufq {
	struct mbuf *mq_head;
	struct mbuf *mq_tail;
	int mq_len;
};
#define MBUFQ_INIT(q) do { (q)->mq_head = NULL; (q)->mq_tail = NULL; (q)->mq_len = 0; } while (0)
#define MBUFQ_FIRST(q) ((q)->mq_head)
#define MBUFQ_LEN(q) ((q)->mq_len)
#define MBUFQ_ENQUEUE(q, m) do { \
	(m)->m_nextpkt = NULL; \
	if ((q)->mq_tail != NULL) \
		(q)->mq_tail->m_nextpkt = (m); \
	else \
		(q)->mq_head = (m); \
	(q)->mq_tail = (m); \
	(q)->mq_len++; \
} while (0)
#define MBUFQ_DEQUEUE(q, m) do { \
	(m) = (q)->mq_head; \
	if ((m) != NULL) { \
		(q)->mq_head = (m)->m_nextpkt; \
		if ((q)->mq_head == NULL) \
			(q)->mq_tail = NULL; \
		(m)->m_nextpkt = NULL; \
		(q)->mq_len--; \
	} \
} while (0)
#define MBUFQ_DRAIN(q) do { \
	struct mbuf *__m; \
	while ((q)->mq_head != NULL) { \
		MBUFQ_DEQUEUE((q), __m); \
		m_freem(__m); \
	} \
} while (0)
#endif

struct mbuf *m_prepend(struct mbuf *, int, int);
struct mbuf *m_gethdr(int, int);
struct mbuf *m_get(int, int);
struct mbuf *m_dup(struct mbuf *, int, int, int);
struct mbuf *m_copypacket(struct mbuf *, int);
struct mbuf *m_split(struct mbuf *, int, int);
void m_cat(struct mbuf *, struct mbuf *);
void m_copyback(struct mbuf *, int, int, const void *);
void m_align(struct mbuf *, int);
void m_move_pkthdr(struct mbuf *, struct mbuf *);
int m_makewritable(struct mbuf **, int, int, int);
int m_leading_space(const struct mbuf *);
int m_trailing_space(const struct mbuf *);
#define M_LEADINGSPACE(m)	m_leading_space(m)
#define M_TRAILINGSPACE(m)	m_trailing_space(m)
#define M_BUFADDR(m)		((m)->m_flags & M_EXT ? (uint8_t *)(m)->m_ext.ext_buf : (m)->m_dat)

#endif /* _RUMP_BWFM_SYS_MBUF_H_ */
