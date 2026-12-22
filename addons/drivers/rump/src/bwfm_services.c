/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Host KPI services required by the pinned NetBSD bwfm, sdmmc and net80211
 * sources inside the single-threaded rump driver host. Backed by librumpuser
 * allocation, mutex/condvar and workqueue services rather than fixture stubs.
 */
#include <sys/param.h>
#include <sys/systm.h>
#include <sys/pool.h>
#include <sys/kthread.h>
#include <sys/mbuf.h>
#include <sys/sysctl.h>
#include <sys/device.h>
#include <prop/proplib.h>
#include <net/if.h>
#include <net/if_ether.h>
#include <net/bpf.h>
#include <dev/sdmmc/sdmmcvar.h>

#include <rump/rumpuser.h>

int max_linkhdr = 64;
int cold;
char hostname[MAXHOSTNAMELEN];
int hostnamelen;

void *
explicit_memset(void *b, int c, size_t len)
{
	volatile uint8_t *p = b;

	for (size_t i = 0; i < len; i++)
		p[i] = (uint8_t)c;
	return b;
}

/* ---------------------------------------------------------------------- */
/* pool_cache(9)                                                           */
/* ---------------------------------------------------------------------- */

struct pool_cache_item {
	struct pool_cache_item *next;
};

struct pool_cache {
	size_t size;
	size_t alloc_size;
	int flags;
	int (*ctor)(void *, void *, int);
	void (*dtor)(void *, void *);
	void *arg;
	struct pool_cache_item *free_list;
	size_t free_count;
	kmutex_t lock;
};

pool_cache_t
pool_cache_init(size_t size, u_int align, u_int align_offset, int flags,
    const char *wchan, void *palloc, int ipl,
    int (*ctor)(void *, void *, int), void (*dtor)(void *, void *), void *arg)
{
	pool_cache_t pc;
	size_t min_size = sizeof(struct pool_cache_item);

	(void)align;
	(void)align_offset;
	(void)wchan;
	(void)palloc;
	(void)ipl;
	if (size == 0)
		return NULL;
	pc = kmem_zalloc(sizeof(*pc), KM_SLEEP);
	if (pc == NULL)
		return NULL;
	pc->size = size;
	pc->alloc_size = size < min_size ? min_size : size;
	pc->flags = flags;
	pc->ctor = ctor;
	pc->dtor = dtor;
	pc->arg = arg;
	mutex_init(&pc->lock, MUTEX_DEFAULT, IPL_NONE);
	return pc;
}

void
pool_cache_destroy(pool_cache_t pc)
{
	struct pool_cache_item *item;

	if (pc == NULL)
		return;
	mutex_enter(&pc->lock);
	while ((item = pc->free_list) != NULL) {
		pc->free_list = item->next;
		if (pc->dtor != NULL)
			pc->dtor(pc->arg, item);
		kmem_free(item, pc->alloc_size);
	}
	pc->free_count = 0;
	mutex_exit(&pc->lock);
	mutex_destroy(&pc->lock);
	kmem_free(pc, sizeof(*pc));
}

int
pool_cache_prime(pool_cache_t pc, int n)
{
	int created = 0;

	if (pc == NULL || n <= 0)
		return 0;
	while (created < n) {
		void *obj = kmem_zalloc(pc->alloc_size, KM_SLEEP);
		struct pool_cache_item *item = obj;

		if (obj == NULL)
			break;
		if (pc->ctor != NULL && pc->ctor(pc->arg, obj, PR_WAITOK) != 0) {
			kmem_free(obj, pc->alloc_size);
			break;
		}
		mutex_enter(&pc->lock);
		item->next = pc->free_list;
		pc->free_list = item;
		pc->free_count++;
		mutex_exit(&pc->lock);
		created++;
	}
	return created;
}

void *
pool_cache_get(pool_cache_t pc, int flags)
{
	struct pool_cache_item *item;
	void *obj;

	if (pc == NULL)
		return NULL;
	mutex_enter(&pc->lock);
	item = pc->free_list;
	if (item != NULL) {
		pc->free_list = item->next;
		pc->free_count--;
	}
	mutex_exit(&pc->lock);
	if (item != NULL) {
		obj = item;
		if ((flags & PR_ZERO) != 0)
			memset(obj, 0, pc->size);
		return obj;
	}
	obj = kmem_zalloc(pc->alloc_size,
	    (flags & PR_NOWAIT) != 0 ? KM_NOSLEEP : KM_SLEEP);
	if (obj == NULL)
		return NULL;
	if (pc->ctor != NULL && pc->ctor(pc->arg, obj, flags) != 0) {
		kmem_free(obj, pc->alloc_size);
		return NULL;
	}
	return obj;
}

void
pool_cache_put(pool_cache_t pc, void *obj)
{
	struct pool_cache_item *item = obj;

	if (pc == NULL || obj == NULL)
		return;
	mutex_enter(&pc->lock);
	item->next = pc->free_list;
	pc->free_list = item;
	pc->free_count++;
	mutex_exit(&pc->lock);
}

/* ---------------------------------------------------------------------- */
/* Mbuf helpers used by bwfm and net80211                                  */
/* ---------------------------------------------------------------------- */

struct mbuf *
m_get(int how, int type)
{
	struct mbuf *m = rump_m_get(0, how);

	if (m != NULL)
		m->m_type = type;
	return m;
}

struct mbuf *
m_gethdr(int how, int type)
{
	struct mbuf *m = rump_m_get(1, how);

	if (m != NULL)
		m->m_type = type;
	return m;
}

int
m_leading_space(const struct mbuf *m)
{
	const uint8_t *base = M_BUFADDR(m);

	return (int)((const uint8_t *)m->m_data - base);
}

int
m_trailing_space(const struct mbuf *m)
{
	const uint8_t *base = M_BUFADDR(m);
	size_t cap = (m->m_flags & M_EXT) != 0 ? (size_t)m->m_ext.ext_size : MSIZE;
	size_t used = (size_t)((const uint8_t *)m->m_data - base) + (size_t)m->m_len;

	return used < cap ? (int)(cap - used) : 0;
}

void
m_align(struct mbuf *m, int len)
{
	size_t cap = (m->m_flags & M_EXT) != 0 ? (size_t)m->m_ext.ext_size : MSIZE;

	if (len >= 0 && (size_t)len <= cap)
		m->m_data = M_BUFADDR(m) + (cap - (size_t)len);
}

struct mbuf *
m_prepend(struct mbuf *m, int len, int how)
{
	struct mbuf *mn;

	if (m == NULL || len < 0)
		return m;
	if (m_leading_space(m) >= len) {
		m->m_data = (uint8_t *)m->m_data - len;
		m->m_len += len;
		if ((m->m_flags & M_PKTHDR) != 0)
			m->m_pkthdr.len += len;
		return m;
	}
	mn = rump_m_get((m->m_flags & M_PKTHDR) != 0, how);
	if (mn == NULL) {
		m_freem(m);
		return NULL;
	}
	if ((m->m_flags & M_PKTHDR) != 0) {
		mn->m_pkthdr = m->m_pkthdr;
		mn->m_pkthdr.len += len;
		m->m_flags &= ~M_PKTHDR;
	}
	mn->m_type = m->m_type;
	mn->m_next = m;
	mn->m_len = len;
	mn->m_data = mn->m_dat + (MSIZE - (size_t)len);
	return mn;
}

void
m_move_pkthdr(struct mbuf *to, struct mbuf *from)
{
	to->m_pkthdr = from->m_pkthdr;
	to->m_flags = (to->m_flags & ~M_PKTHDR) | (from->m_flags & (M_PKTHDR | M_MCAST | M_BCAST));
	from->m_flags &= ~M_PKTHDR;
	from->m_pkthdr.rcvif = NULL;
	from->m_pkthdr.ctx = NULL;
}

void
m_cat(struct mbuf *m, struct mbuf *n)
{
	while (m->m_next != NULL)
		m = m->m_next;
	m->m_next = n;
}

struct mbuf *
m_copypacket(struct mbuf *m, int how)
{
	int total = m_length(m);
	struct mbuf *copy;

	if (total < 0 || total > MCLBYTES)
		return NULL;
	copy = m_getcl(how, m->m_type, M_PKTHDR);
	if (copy == NULL)
		return NULL;
	copy->m_pkthdr = m->m_pkthdr;
	copy->m_pkthdr.len = total;
	copy->m_len = total;
	m_copydata(m, 0, total, copy->m_data);
	return copy;
}

int
m_makewritable(struct mbuf **mp, int off, int len, int how)
{
	struct mbuf *m = *mp;
	int total;
	struct mbuf *copy;

	(void)off;
	(void)len;
	if (m == NULL)
		return ENOBUFS;
	total = m_length(m);
	if (total > MCLBYTES)
		return ENOBUFS;
	if (m->m_next == NULL && (m->m_flags & M_EXT) == 0)
		return 0;
	copy = m_copypacket(m, how);
	if (copy == NULL)
		return ENOBUFS;
	m_freem(m);
	*mp = copy;
	return 0;
}

/* ---------------------------------------------------------------------- */
/* Kernel helpers                                                          */
/* ---------------------------------------------------------------------- */

char *
kmem_asprintf(const char *fmt, ...)
{
	va_list ap, ap2;
	int needed;
	char *buf;

	va_start(ap, fmt);
	va_copy(ap2, ap);
	needed = vsnprintf(NULL, 0, fmt, ap);
	va_end(ap);
	if (needed < 0) {
		va_end(ap2);
		return NULL;
	}
	buf = kmem_alloc((size_t)needed + 1, KM_SLEEP);
	if (buf != NULL)
		(void)vsnprintf(buf, (size_t)needed + 1, fmt, ap2);
	va_end(ap2);
	return buf;
}

void *
kmem_intr_zalloc(size_t size, int flags)
{
	return kmem_zalloc(size, flags);
}

void
kmem_intr_free(void *ptr, size_t size)
{
	kmem_free(ptr, size);
}

int
copyin(const void *uaddr, void *kaddr, size_t len)
{
	if (uaddr == NULL || kaddr == NULL)
		return EFAULT;
	memcpy(kaddr, uaddr, len);
	return 0;
}

int
getticks(void)
{
	struct timeval tv;

	getmicrouptime(&tv);
	return (int)((uint64_t)tv.tv_sec * 1000ULL + (uint64_t)(tv.tv_usec / 1000));
}

unsigned int
atomic_dec_uint_nv(volatile unsigned int *ptr)
{
	return __atomic_sub_fetch(ptr, 1U, __ATOMIC_ACQ_REL);
}

size_t
cprng_fast(void *buf, size_t len)
{
	size_t done = 0;

	if (buf == NULL || len == 0)
		return 0;
	if (rumpuser_getrandom(buf, len, 0, &done) != 0 || done != len)
		panic("cprng_fast: entropy unavailable");
	return done;
}

bool
cpu_intr_p(void)
{
	return false;
}

int
ppsratecheck(struct timeval *lasttime, int *curpps, int maxpps)
{
	struct timeval now;

	getmicrouptime(&now);
	if (now.tv_sec != lasttime->tv_sec) {
		*lasttime = now;
		*curpps = 0;
	}
	if (*curpps >= maxpps)
		return 0;
	(*curpps)++;
	return 1;
}

int
ratecheck(struct timeval *lasttime, const struct timeval *mininterval)
{
	struct timeval now;
	int64_t diff_us, min_us;

	getmicrouptime(&now);
	diff_us = ((int64_t)now.tv_sec - (int64_t)lasttime->tv_sec) * 1000000LL +
	    ((int64_t)now.tv_usec - (int64_t)lasttime->tv_usec);
	min_us = (int64_t)mininterval->tv_sec * 1000000LL + (int64_t)mininterval->tv_usec;
	if (diff_us < min_us)
		return 0;
	*lasttime = now;
	return 1;
}

void
hexdump(int (*prf)(const char *, ...), const char *msg, const void *base, size_t len)
{
	const uint8_t *p = base;

	if (msg != NULL)
		prf("%s (%zu bytes):\n", msg, len);
	for (size_t i = 0; i < len; i += 16) {
		size_t n = len - i < 16 ? len - i : 16;
		prf("%04zx:", i);
		for (size_t j = 0; j < n; j++)
			prf(" %02x", p[i + j]);
		prf("\n");
	}
}

/* ---------------------------------------------------------------------- */
/* Net/BPF/ifnet/autoconf hooks                                            */
/* ---------------------------------------------------------------------- */

void
bpf_attach2(struct ifnet *ifp, u_int dlt, u_int hdrlen, void *dp)
{
	(void)ifp;
	(void)dlt;
	(void)hdrlen;
	(void)dp;
}

void
bpf_detach(struct ifnet *ifp)
{
	(void)ifp;
}

void
bpf_mtap3(void *bp, struct mbuf *m, u_int direction)
{
	(void)bp;
	(void)m;
	(void)direction;
}

void
ether_ifdetach(struct ifnet *ifp)
{
	if (ifp != NULL && ifp->if_sadl != NULL) {
		kmem_free(ifp->if_sadl, sizeof(struct sockaddr_dl));
		ifp->if_sadl = NULL;
	}
}

char *
ether_snprintf(char *buf, size_t len, const uint8_t *mac)
{
	snprintf(buf, len, "%02x:%02x:%02x:%02x:%02x:%02x",
	    mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
	return buf;
}

void
if_initialize(struct ifnet *ifp)
{
	if_attach(ifp);
}

void
if_register(struct ifnet *ifp)
{
	rump_host_ifnet = ifp;
}

void
if_detach(struct ifnet *ifp)
{
	if (rump_host_ifnet == ifp)
		rump_host_ifnet = NULL;
	if (ifp != NULL)
		mutex_destroy(&ifp->if_ioctl_lock);
}

struct ifpercpuq *
if_percpuq_create(struct ifnet *ifp)
{
	struct ifpercpuq *q = kmem_zalloc(sizeof(*q), KM_SLEEP);

	if (q != NULL)
		q->ifp = ifp;
	return q;
}

void
if_start_lock(struct ifnet *ifp)
{
	if (ifp != NULL && ifp->if_start != NULL &&
	    (ifp->if_flags & IFF_RUNNING) != 0)
		ifp->if_start(ifp);
}

int
ifioctl_common(struct ifnet *ifp, u_long cmd, void *data)
{
	return ether_ioctl(ifp, cmd, data);
}

int
vlan_has_tag(struct mbuf *m)
{
	(void)m;
	return 0;
}

uint16_t
vlan_get_tag(struct mbuf *m)
{
	(void)m;
	return 0;
}

int
vlan_set_tag(struct mbuf *m, uint16_t tag)
{
	(void)m;
	(void)tag;
	return EOPNOTSUPP;
}

void
rt_ieee80211msg(struct ifnet *ifp, int what, void *data, size_t data_len)
{
	(void)ifp;
	(void)what;
	(void)data;
	(void)data_len;
}

static void (*pending_mountroot_fn)(device_t);
static device_t pending_mountroot_dev;

void
config_mountroot(device_t dev, void (*fn)(device_t))
{
	pending_mountroot_dev = dev;
	pending_mountroot_fn = fn;
}

void
raven_bwfm_run_mountroot(void)
{
	void (*fn)(device_t) = pending_mountroot_fn;
	device_t dev = pending_mountroot_dev;

	pending_mountroot_fn = NULL;
	pending_mountroot_dev = NULL;
	if (fn != NULL && dev != NULL)
		fn(dev);
}

void
config_interrupts(device_t dev, void (*fn)(device_t))
{
	if (fn != NULL && dev != NULL)
		fn(dev);
}

void config_pending_incr(device_t dev) { (void)dev; }
void config_pending_decr(device_t dev) { (void)dev; }

void
pmf_device_deregister(device_t dev)
{
	if (dev != NULL) {
		dev->dv_suspend = NULL;
		dev->dv_resume = NULL;
	}
}

extern const char *raven_bwfm_board_compatible(void);

const char *
pmf_get_platform(const char *key)
{
	if (key != NULL && strcmp(key, "system-product") == 0)
		return raven_bwfm_board_compatible();
	return NULL;
}

bool
prop_dictionary_get_string(prop_dictionary_t dict, const char *key,
    const char **out)
{
	(void)dict;
	(void)key;
	if (out != NULL)
		*out = NULL;
	return false;
}

int
kthread_create(int pri, int flag, void *ci, void (*func)(void *),
    void *arg, struct lwp **newlp, const char *fmt, ...)
{
	(void)pri; (void)flag; (void)ci; (void)func;
	(void)arg; (void)newlp; (void)fmt;
	return EOPNOTSUPP;
}

void
kthread_exit(int ecode)
{
	panic("kthread_exit(%d) called in single-threaded rump host", ecode);
}

int
sysctl_query(SYSCTLFN_ARGS)
{
	(void)name; (void)namelen; (void)oldp; (void)oldlenp;
	(void)newp; (void)newlen; (void)oname; (void)l; (void)rnode;
	return EOPNOTSUPP;
}

/* Selected SDIO card inventory is provided by Card::into_netbsd; SD memory
 * discovery is not part of this host. */
void sdmmc_check_cis_quirks(struct sdmmc_function *sf) { (void)sf; }
int sdmmc_read_cis(struct sdmmc_function *sf, struct sdmmc_cis *cis) { (void)sf; (void)cis; return EOPNOTSUPP; }
int sdmmc_mem_enable(struct sdmmc_softc *sc) { (void)sc; return EOPNOTSUPP; }
int sdmmc_mem_init(struct sdmmc_softc *sc, struct sdmmc_function *sf) { (void)sc; (void)sf; return EOPNOTSUPP; }
void sdmmc_mem_scan(struct sdmmc_softc *sc) { (void)sc; }

/* Explicit link-set runner so ieee80211_funcs registration is deterministic. */
typedef void (*ieee80211_setup_func)(void);
__link_set_decl(ieee80211_funcs, ieee80211_setup_func);

void
raven_bwfm_init_80211_funcs(void)
{
	ieee80211_setup_func const *fn;

	__link_set_foreach(fn, ieee80211_funcs) {
		if (*fn != NULL)
			(**fn)();
	}
}
