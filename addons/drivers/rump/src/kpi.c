/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Raven host shim for the NetBSD rump driver host.
 *
 * The unmodified NetBSD lib/librumpuser sources provide the host services
 * (memory, time, locks, file descriptors).  This file provides the NetBSD
 * kernel API an unmodified driver calls: autoconf attach, bus_space, PCI
 * configuration/MMIO and interrupt delivery.  Hardware access is the Raven
 * driver-object contract: devd transfers the PCI BAR, the configuration page
 * and the IRQ object; this shim maps them and never touches the device
 * directly.
 *
 * The autoconf sequence follows sys/kern/subr_autoconf.c: config_found()
 * searches the cfdata table, config_match() asks the attachment, the best
 * match is attached, config_attach() prints "<xname> at <parent>" and calls
 * the attachment's attach routine.  The full kernel autoconf needs the
 * complete NetBSD kernel and is not part of this userland host; the
 * divergence is recorded in the report.
 */

#include <rump_kpi.h>
#include <rump_log_line.h>
#include <dev/pci/pcivar.h>

#define RUMP__CURLWP_PRIVATE 1
#include <rump/rumpuser.h>
#include <raven_host_syscall.h>

#define RUMP_HOST_MAX_ATTACH 8

#define RAVEN_SELF_PROC 0
#define RAVEN_PROT_READ 1
#define RAVEN_PROT_WRITE 2
#define RAVEN_MAP_PACK(prot) ((prot) | (0 << 8))

struct bus_space_tag {
	int bst_id;
};

struct rump_intr_handle {
	unsigned int ih_line;
};

struct rump_host_state {
	volatile uint8_t *bar;
	bus_size_t bar_size;
	int bar_index;
	volatile uint8_t *config;
	bus_size_t config_size;
	int irq_handle;
	int (*irq_func)(void *);
	void *irq_arg;
	int irq_count;
	char xname[DEVICE_XNAME_SIZE];
};

static struct rump_host_state host;
static struct bus_space_tag host_memt;
static struct cfdata *all_cfdata;
static struct cfattach *all_cfattach[RUMP_HOST_MAX_ATTACH];
static const char *all_cfattach_name[RUMP_HOST_MAX_ATTACH];
static int all_cfattach_count;

extern struct cfattachinit cfattachinit[];

/* ---------------------------------------------------------------------- */
/* Raven syscalls                                                          */
/* ---------------------------------------------------------------------- */

void *
rump_host_map(int handle, bus_size_t length, int write)
{
	int prot = RAVEN_PROT_READ | (write ? RAVEN_PROT_WRITE : 0);
	long ret;

	ret = raven_syscall6(RAVEN_SYSCALL_MAP, RAVEN_SELF_PROC, (long)handle,
	    0, 0, (long)length, RAVEN_MAP_PACK(prot));
	if (ret < 0)
		return NULL;
	return (void *)(uintptr_t)ret;
}

#ifdef RUMP_HOST_VCAUDIO
#define HOST_LOCAL _Thread_local
#else
#define HOST_LOCAL
#endif
static HOST_LOCAL struct rump_log_line diagnostic;

static void
log_record(const char *buf, size_t length)
{
	(void)raven_syscall6(RAVEN_SYSCALL_SYSTEM_LOG, 0, (long)buf,
	    (long)length, 0, 0, 0);
}

void
rump_host_write(const char *buf, size_t length)
{
	rump_log_append(&diagnostic, log_record, buf, length);
}

void
rump_host_vprintf(const char *format, va_list ap)
{
	/* Single-threaded host. Keep formatting off the driver stack and
	 * allocation-free even during panic. */
	static HOST_LOCAL char buf[sizeof(diagnostic.data)];
	int length;

	length = vsnprintf(buf, sizeof(buf), format, ap);
	if (length > 0 && (size_t)length < sizeof(buf)) {
		rump_host_write(buf, (size_t)length);
	} else if (length > 0) {
		/* Do not join the next diagnostic to a truncated fragment. */
		static const char tail[] = "...\n";
		rump_host_write(buf, sizeof(buf) - sizeof(tail));
		rump_host_write(tail, sizeof(tail) - 1);
	}
}

void
rump_host_printf(const char *format, ...)
{
	va_list ap;

	va_start(ap, format);
	rump_host_vprintf(format, ap);
	va_end(ap);
}

/* ---------------------------------------------------------------------- */
/* rump host runtime                                                       */
/* ---------------------------------------------------------------------- */

static void
rump_host_unsched(int nlocks, int *nlocksp, void *interlock)
{
	(void)interlock;
	if (nlocksp != NULL)
		*nlocksp = 0;
	(void)nlocks;
}

static void
rump_host_sched(int nlocks, void *interlock)
{
	(void)nlocks;
	(void)interlock;
}

static void
rump_host_schedule(void)
{
}

static void
rump_host_unschedule(void)
{
}

static void
rump_host_lwproc_switch(struct lwp *l)
{
	(void)l;
}

static void
rump_host_lwproc_release(void)
{
}

static int
rump_host_lwproc_rfork(void *arg, int flags, const char *name)
{
	(void)arg;
	(void)flags;
	(void)name;
	return ENOSYS;
}

static int
rump_host_lwproc_newlwp(pid_t pid)
{
	(void)pid;
	return ENOSYS;
}

static struct lwp *
rump_host_lwproc_curlwp(void)
{
	return NULL;
}

static int
rump_host_syscall(int number, void *args, long *retval)
{
	(void)number;
	(void)args;
	(void)retval;
	return ENOSYS;
}

static void
rump_host_lwpexit(void)
{
}

static void
rump_host_execnotify(const char *path)
{
	(void)path;
}

static pid_t
rump_host_getpid(void)
{
	return 1;
}

static const struct rumpuser_hyperup rump_hyperup = {
	.hyp_schedule = rump_host_schedule,
	.hyp_unschedule = rump_host_unschedule,
	.hyp_backend_unschedule = rump_host_unsched,
	.hyp_backend_schedule = rump_host_sched,
	.hyp_lwproc_switch = rump_host_lwproc_switch,
	.hyp_lwproc_release = rump_host_lwproc_release,
	.hyp_lwproc_rfork = rump_host_lwproc_rfork,
	.hyp_lwproc_newlwp = rump_host_lwproc_newlwp,
	.hyp_lwproc_curlwp = rump_host_lwproc_curlwp,
	.hyp_syscall = rump_host_syscall,
	.hyp_lwpexit = rump_host_lwpexit,
	.hyp_execnotify = rump_host_execnotify,
	.hyp_getpid = rump_host_getpid,
};

int
rump_host_runtime_init(void)
{
	int error;

	error = rumpuser_init(RUMPUSER_VERSION, &rump_hyperup);
	if (error != 0)
		return error;
#ifndef RUMP_HOST_VCAUDIO
	/* The host is single-threaded; give the dummy lwp an identity so
	 * mutex_owned() and cv ownership work. */
	rumpuser_curlwpop(RUMPUSER_LWP_SET, (struct lwp *)1);
#endif
	return 0;
}

/* ---------------------------------------------------------------------- */
/* console and panic                                                       */
/* ---------------------------------------------------------------------- */

void
aprint_normal(const char *format, ...)
{
	va_list ap;

	va_start(ap, format);
	rump_host_vprintf(format, ap);
	va_end(ap);
}

void
aprint_verbose(const char *format, ...)
{
	va_list ap;

	va_start(ap, format);
	rump_host_vprintf(format, ap);
	va_end(ap);
}

void
aprint_error(const char *format, ...)
{
	va_list ap;

	va_start(ap, format);
	rump_host_vprintf(format, ap);
	va_end(ap);
}

void
aprint_debug(const char *format, ...)
{
	va_list ap;

	va_start(ap, format);
	rump_host_vprintf(format, ap);
	va_end(ap);
}

void
aprint_naive(const char *format, ...)
{
	/* NetBSD supplies this as an alternative to the normal message.
	 * Emitting both splits the pending attachment name from its details. */
	(void)format;
}

void
device_printf(device_t dev, const char *format, ...)
{
	va_list ap;

	rump_host_printf("%s: ", device_xname(dev));
	va_start(ap, format);
	rump_host_vprintf(format, ap);
	va_end(ap);
}

void
panic(const char *format, ...)
{
	va_list ap;

	rump_log_flush(&diagnostic, log_record);
	rump_host_printf("panic: ");
	va_start(ap, format);
	rump_host_vprintf(format, ap);
	va_end(ap);
	rump_host_printf("\n");
	rumpuser_exit(RUMPUSER_PANIC);
}

/* ---------------------------------------------------------------------- */
/* memory, time and locks                                                  */
/* ---------------------------------------------------------------------- */

void *
kmem_alloc(size_t size, int flags)
{
	void *ptr = NULL;

	if (rumpuser_malloc(size, 0, &ptr) != 0)
		return NULL;
	if ((flags & KM_ZERO) != 0)
		memset(ptr, 0, size);
	return ptr;
}

void *
kmem_zalloc(size_t size, int flags)
{
	return kmem_alloc(size, flags | KM_ZERO);
}

void
kmem_free(void *ptr, size_t size)
{
	rumpuser_free(ptr, size);
}

void *
kern_malloc(unsigned long size, int flags)
{
	void *ptr = kmem_zalloc(size, KM_SLEEP);

	(void)flags;
	return ptr;
}

void *
kern_realloc(void *ptr, unsigned long size, int flags)
{
	(void)ptr;
	(void)flags;
	return NULL;
}

void
kern_free(void *ptr)
{
	kmem_free(ptr, 0);
}

void
delay(unsigned int microseconds)
{
#ifdef RUMP_HOST_GENET
	/* An MDIO poll is 10 us. Sleeping for a scheduler tick here stalls
	 * both rings on this single-threaded host. Bound clock reads even
	 * when the counter is unavailable or has coarse resolution. */
	if (microseconds == 10) {
		int64_t sec, start;
		long ns, first;
		if (!rumpuser_clock_gettime(RUMPUSER_CLOCK_ABSMONO, &start, &first)) {
			for (int i = 0; i < 64; i++) {
				if (rumpuser_clock_gettime(RUMPUSER_CLOCK_ABSMONO,
				    &sec, &ns))
					break;
				if ((sec - start) * 1000000000L + ns - first >= 10000)
					return;
			}
		}
	}
#endif
	if (rumpuser_clock_sleep(RUMPUSER_CLOCK_RELWALL,
	    (int64_t)(microseconds / 1000000U),
	    (long)(microseconds % 1000000U) * 1000L) != 0)
		panic("delay: clock_sleep failed");
}

void
getmicrouptime(struct timeval *tv)
{
	int64_t sec;
	long nsec;

	if (rumpuser_clock_gettime(RUMPUSER_CLOCK_RELWALL, &sec, &nsec) != 0)
		panic("getmicrouptime: clock_gettime failed");
	tv->tv_sec = (time_t)sec;
	tv->tv_usec = (suseconds_t)(nsec / 1000L);
}

int
tsleep(void *ident, int priority, const char *wmesg, int timo)
{
	(void)ident;
	(void)priority;
	(void)wmesg;
	(void)timo;
	panic("tsleep is not available in the one-shot rump host");
}

void
wakeup(void *ident)
{
	(void)ident;
}

void
mutex_init(kmutex_t *mtx, int type, int ipl)
{
	(void)type;
	(void)ipl;
	rumpuser_mutex_init((struct rumpuser_mtx **)&mtx->mtx_obj,
	    RUMPUSER_MTX_KMUTEX);
}

void
mutex_destroy(kmutex_t *mtx)
{
	rumpuser_mutex_destroy(mtx->mtx_obj);
	mtx->mtx_obj = NULL;
}

void
mutex_enter(kmutex_t *mtx)
{
	rumpuser_mutex_enter(mtx->mtx_obj);
}

void
mutex_exit(kmutex_t *mtx)
{
	rumpuser_mutex_exit(mtx->mtx_obj);
}

bool
mutex_owned(kmutex_t *mtx)
{
	struct lwp *owner = NULL;

	rumpuser_mutex_owner(mtx->mtx_obj, &owner);
	return owner != NULL;
}

int
mutex_tryenter(kmutex_t *mtx)
{
	return rumpuser_mutex_tryenter(mtx->mtx_obj) == 0;
}

void
cv_init(kcondvar_t *cv, const char *name)
{
	(void)name;
	rumpuser_cv_init((struct rumpuser_cv **)&cv->cv_obj);
}

void
cv_destroy(kcondvar_t *cv)
{
	rumpuser_cv_destroy(cv->cv_obj);
	cv->cv_obj = NULL;
}

void
cv_wait(kcondvar_t *cv, kmutex_t *mtx)
{
	rumpuser_cv_wait(cv->cv_obj, mtx->mtx_obj);
}

#ifdef RUMP_HOST_BWFM
extern int raven_bwfm_cv_timedwait(kcondvar_t *, kmutex_t *, int);
extern void raven_bwfm_cv_wake(kcondvar_t *);
#endif

int
cv_timedwait(kcondvar_t *cv, kmutex_t *mtx, int ticks)
{
#ifdef RUMP_HOST_BWFM
	return raven_bwfm_cv_timedwait(cv, mtx, ticks);
#endif
	/* One tick is one millisecond in this host. */
	return rumpuser_cv_timedwait(cv->cv_obj, mtx->mtx_obj,
	    ticks / 1000, (long)(ticks % 1000) * 1000000L);
}

void
cv_signal(kcondvar_t *cv)
{
#ifdef RUMP_HOST_BWFM
	raven_bwfm_cv_wake(cv);
#endif
	rumpuser_cv_signal(cv->cv_obj);
}

void
cv_broadcast(kcondvar_t *cv)
{
#ifdef RUMP_HOST_BWFM
	raven_bwfm_cv_wake(cv);
#endif
	rumpuser_cv_broadcast(cv->cv_obj);
}

/* ---------------------------------------------------------------------- */
/* autoconf                                                                */
/* ---------------------------------------------------------------------- */

static struct cfdriver *
config_cfdriver_lookup(const char *name)
{
	struct cfdriver *cd;
	extern struct cfdriver mainbus_cd, pci_cd, rumpstub_cd, virtio_cd,
	    vioif_cd;
#ifdef RUMP_HOST_GENET
	extern struct cfdriver genet_cd, brgphy_cd;
#endif
#ifdef RUMP_HOST_BWFM
	extern struct cfdriver bwfm_cd, sdmmc_cd;
#endif
	struct cfdriver *const drivers[] = {
		&mainbus_cd, &pci_cd, &rumpstub_cd, &virtio_cd, &vioif_cd,
#ifdef RUMP_HOST_GENET
		&genet_cd, &brgphy_cd,
#endif
#ifdef RUMP_HOST_BWFM
		&bwfm_cd, &sdmmc_cd,
#endif
		NULL
	};
	int i;

	for (i = 0; drivers[i] != NULL; i++) {
		cd = drivers[i];
		if (strcmp(cd->cd_name, name) == 0)
			return cd;
	}
	return NULL;
}

void
config_register_cfattach(const char *name, struct cfattach *ca)
{
	if (all_cfattach_count >= RUMP_HOST_MAX_ATTACH)
		panic("config_register_cfattach: table full");
	all_cfattach_name[all_cfattach_count] = name;
	all_cfattach[all_cfattach_count] = ca;
	all_cfattach_count++;
}

static struct cfattach *
config_cfattach_lookup(const char *name, const char *atname)
{
	int i;

	(void)atname;
	for (i = 0; i < all_cfattach_count; i++) {
		if (strcmp(all_cfattach_name[i], name) == 0)
			return all_cfattach[i];
	}
	return NULL;
}

void
config_init(struct cfdata *table)
{
	const struct cfattachinit *cfai;

	if (table != NULL)
		all_cfdata = table;
	for (cfai = cfattachinit; cfai->cfai_name != NULL; cfai++) {
		if (cfai->cfai_list == NULL || cfai->cfai_list[0] == NULL)
			continue;
		config_register_cfattach(cfai->cfai_name, cfai->cfai_list[0]);
	}
}

static int
config_parent_match(device_t parent, const struct cfparent *pspec)
{
	struct cfdriver *pcd;

	if (pspec == NULL)
		return 0;
	if (parent == NULL)
		return 0;
	pcd = parent->dv_cfdriver;
	if (pspec->cfp_parent != NULL &&
	    strcmp(pspec->cfp_parent, pcd->cd_name) != 0)
		return 0;
	if (pspec->cfp_unit != DVUNIT_ANY &&
	    pspec->cfp_unit != parent->dv_unit)
		return 0;
	return 1;
}

int
config_match(device_t parent, cfdata_t cf, void *aux)
{
	struct cfattach *ca;

	ca = config_cfattach_lookup(cf->cf_name, cf->cf_atname);
	if (ca == NULL || ca->ca_match == NULL)
		return 0;
	return (*ca->ca_match)(parent, cf, aux);
}

int
config_probe(device_t parent, cfdata_t cf, void *aux)
{
	return config_match(parent, cf, aux);
}

cfdata_t
config_search(device_t parent, void *aux, cfprint_t print)
{
	cfdata_t cf, best = NULL;
	int bestpri = 0, pri;

	(void)print;
	for (cf = all_cfdata; cf != NULL && cf->cf_name != NULL; cf++) {
		if (cf->cf_fstate == FSTATE_FOUND ||
		    cf->cf_fstate == FSTATE_DSTAR ||
		    cf->cf_fstate == FSTATE_DNOTFOUND)
			continue;
		if (!config_parent_match(parent, cf->cf_pspec))
			continue;
		pri = config_match(parent, cf, aux);
		if (pri > bestpri) {
			best = cf;
			bestpri = pri;
		}
	}
	return best;
}

device_t
config_rootfound(const char *rootname, void *aux)
{
	cfdata_t cf;

	for (cf = all_cfdata; cf != NULL && cf->cf_name != NULL; cf++) {
		if (cf->cf_pspec != NULL)
			continue;
		if (strcmp(cf->cf_name, rootname) != 0)
			continue;
		return config_attach(NULL, cf, aux, NULL);
	}
	return NULL;
}

device_t
config_attach(device_t parent, cfdata_t cf, void *aux, cfprint_t print)
{
	struct cfattach *ca;
	struct cfdriver *cd;
	device_t dev;

	ca = config_cfattach_lookup(cf->cf_name, cf->cf_atname);
	if (ca == NULL)
		return NULL;
	cd = config_cfdriver_lookup(cf->cf_name);
	if (cd == NULL)
		return NULL;
	dev = kmem_zalloc(sizeof(*dev), KM_SLEEP);
	if (dev == NULL)
		panic("config_attach: device allocation failed");
	dev->dv_cfdata = cf;
	dev->dv_cfdriver = cd;
	dev->dv_cfattach = ca;
	dev->dv_unit = (int)cf->cf_unit;
	dev->dv_parent = parent;
	dev->dv_flags = ca->ca_flags;
	dev->dv_class = cd->cd_class;
	snprintf(dev->dv_xname, sizeof(dev->dv_xname), "%s%d", cf->cf_name,
	    dev->dv_unit);
	if ((ca->ca_flags & DVF_PRIV_ALLOC) != 0 && ca->ca_devsize != 0) {
		dev->dv_private = kmem_zalloc(ca->ca_devsize, KM_SLEEP);
		if (dev->dv_private == NULL)
			panic("config_attach: softc allocation failed");
	}
	cf->cf_fstate = FSTATE_FOUND;
	/* Keep unterminated attachment messages local to each device,
	 * including recursive attachment of a child bus. */
	rump_log_flush(&diagnostic, log_record);
	if (parent == NULL) {
		aprint_normal("%s (root)", device_xname(dev));
	} else {
		dev->dv_sibling = parent->dv_child;
		parent->dv_child = dev;
		aprint_normal("%s at %s", device_xname(dev),
		    device_xname(parent));
		if (print != NULL)
			(void)(*print)(aux, NULL);
	}
	if (ca->ca_attach != NULL)
		(*ca->ca_attach)(parent, dev, aux);
	rump_log_flush(&diagnostic, log_record);
	return dev;
}

int
config_stdsubmatch(device_t parent, cfdata_t cf, const int *locs, void *aux)
{
	if (locs != NULL && cf->cf_loc != NULL &&
	    cf->cf_loc[0] != -1 && cf->cf_loc[0] != locs[0])
		return 0;
	return config_match(parent, cf, aux);
}

device_t
config_found(device_t parent, void *aux, cfprint_t print,
    const struct cfargs *args)
{
	cfdata_t cf;

	if (args == NULL) {
		cf = config_search(parent, aux, print);
	} else {
		cfdata_t best = NULL;
		int priority = 0;
		for (cf = all_cfdata; cf && cf->cf_name; cf++) {
			if (cf->cf_fstate != FSTATE_NOTFOUND ||
			    !config_parent_match(parent, cf->cf_pspec))
				continue;
			if (args->iattr != NULL &&
			    (cf->cf_pspec->cfp_iattr == NULL ||
			    strcmp(args->iattr, cf->cf_pspec->cfp_iattr) != 0))
				continue;
			int match = args->submatch ?
			    args->submatch(parent, cf, args->locators, aux) :
			    config_match(parent, cf, aux);
			if (match > priority) {
				best = cf;
				priority = match;
			}
		}
		cf = best;
	}
	if (cf != NULL)
		return config_attach(parent, cf, aux, print);
	if (print != NULL && (*print)(aux, device_xname(parent)) == UNCONF)
		aprint_normal(" not configured\n");
	return NULL;
}

int
config_detach(device_t dev, int flags)
{
	struct cfattach *ca = dev->dv_cfattach;

	if (ca != NULL && ca->ca_detach != NULL) {
		int error = (*ca->ca_detach)(dev, flags);

		if (error != 0)
			return error;
	}
	dev->dv_cfdata->cf_fstate = FSTATE_NOTFOUND;
	kmem_free(dev->dv_private, ca != NULL ? ca->ca_devsize : 0);
	kmem_free(dev, sizeof(*dev));
	return 0;
}

int
config_finalize_register(device_t dev, int (*callback)(device_t))
{
	(void)dev;
	(void)callback;
	return 0;
}

int
config_detach_children(device_t dev, int flags)
{
	device_t child, next;
	int error;

	for (child = dev->dv_child; child != NULL; child = next) {
		next = child->dv_sibling;
		error = config_detach(child, flags);
		if (error != 0)
			return error;
	}
	dev->dv_child = NULL;
	return 0;
}

void
device_register(device_t dev, void *aux)
{
	(void)dev;
	(void)aux;
}

int
device_is_a(device_t dev, const char *name)
{
	return dev != NULL && dev->dv_cfdriver != NULL &&
	    strcmp(dev->dv_cfdriver->cd_name, name) == 0;
}

/* ---------------------------------------------------------------------- */
/* bus_space                                                               */
/* ---------------------------------------------------------------------- */

int
bus_space_map(bus_space_tag_t tag, bus_addr_t addr, bus_size_t size,
    int flags, bus_space_handle_t *handlep)
{
	(void)tag;
	(void)flags;
	if (host.bar == NULL)
		return ENXIO;
	if (addr > host.bar_size || size > host.bar_size - addr)
		return ENXIO;
	*handlep = (bus_space_handle_t)((uintptr_t)host.bar + (uintptr_t)addr);
	return 0;
}

void
bus_space_unmap(bus_space_tag_t tag, bus_space_handle_t handle, bus_size_t size)
{
	(void)tag;
	(void)handle;
	(void)size;
}

int
bus_space_subregion(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset, bus_size_t size, bus_space_handle_t *handlep)
{
	(void)tag;
	(void)size;
	*handlep = handle + offset;
	return 0;
}

void
bus_space_barrier(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset, bus_size_t length, int flags)
{
	(void)tag;
	(void)handle;
	(void)offset;
	(void)length;
	if ((flags & (BUS_SPACE_BARRIER_READ | BUS_SPACE_BARRIER_WRITE)) != 0)
		__sync_synchronize();
}

uint8_t
bus_space_read_1(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset)
{
	(void)tag;
	return *(volatile uint8_t *)(handle + offset);
}

uint16_t
bus_space_read_2(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset)
{
	(void)tag;
	return *(volatile uint16_t *)(handle + offset);
}

uint32_t
bus_space_read_4(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset)
{
	(void)tag;
#ifdef RUMP_HOST_VCAUDIO
	if (handle || offset)
		panic("vchiq: doorbell read failed");
	/* Only a latched DOORBELL0 bit 2 can signal the receive capability. */
	return 4;
#else
	return *(volatile uint32_t *)(handle + offset);
#endif
}

uint64_t
bus_space_read_8(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset)
{
	(void)tag;
	return *(volatile uint64_t *)(handle + offset);
}

void
bus_space_write_1(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset, uint8_t value)
{
	(void)tag;
	*(volatile uint8_t *)(handle + offset) = value;
}

void
bus_space_write_2(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset, uint16_t value)
{
	(void)tag;
	*(volatile uint16_t *)(handle + offset) = value;
}

void
bus_space_write_4(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset, uint32_t value)
{
	(void)tag;
#ifdef RUMP_HOST_VCAUDIO
	extern int vchiq_signal_peer(void);
	if (handle || offset != 8 || value || vchiq_signal_peer())
		panic("vchiq: doorbell write failed");
#else
	*(volatile uint32_t *)(handle + offset) = value;
#endif
}

void
bus_space_write_8(bus_space_tag_t tag, bus_space_handle_t handle,
    bus_size_t offset, uint64_t value)
{
	(void)tag;
	*(volatile uint64_t *)(handle + offset) = value;
}

/* ---------------------------------------------------------------------- */
/* PCI                                                                     */
/* ---------------------------------------------------------------------- */

pcitag_t
pci_make_tag(pci_chipset_tag_t pc, int bus, int device, int function)
{
	(void)pc;
	return ((pcitag_t)(bus & 0xff) << 16) |
	    ((pcitag_t)(device & 0x1f) << 8) |
	    (pcitag_t)(function & 0x7);
}

void
pci_decompose_tag(pci_chipset_tag_t pc, pcitag_t tag, int *busp,
    int *devicep, int *functionp)
{
	(void)pc;
	if (busp != NULL)
		*busp = (int)((tag >> 16) & 0xff);
	if (devicep != NULL)
		*devicep = (int)((tag >> 8) & 0x1f);
	if (functionp != NULL)
		*functionp = (int)(tag & 0x7);
}

pcireg_t
pci_conf_read(pci_chipset_tag_t pc, pcitag_t tag, int reg)
{
	(void)pc;
	(void)tag;
	if (host.config == NULL || reg < 0 ||
	    (bus_size_t)reg + sizeof(pcireg_t) > host.config_size)
		return 0xffffffffU;
	return *(volatile pcireg_t *)(host.config + reg);
}

void
pci_conf_write(pci_chipset_tag_t pc, pcitag_t tag, int reg, pcireg_t value)
{
	(void)pc;
	(void)tag;
	if (host.config == NULL || reg < 0 ||
	    (bus_size_t)reg + sizeof(pcireg_t) > host.config_size)
		return;
	*(volatile pcireg_t *)(host.config + reg) = value;
}

pcireg_t
pci_mapreg_type(pci_chipset_tag_t pc, pcitag_t tag, int reg)
{
	return pci_conf_read(pc, tag, reg) & PCI_MAPREG_TYPE_MASK;
}

int
pci_mapreg_info(pci_chipset_tag_t pc, pcitag_t tag, int reg, pcireg_t type,
    bus_addr_t *basep, bus_size_t *sizep, int *flagsp)
{
	(void)pc;
	(void)tag;
	(void)type;
	if (reg != PCI_BAR(host.bar_index) || host.bar == NULL)
		return ENOENT;
	if (basep != NULL)
		*basep = 0;
	if (sizep != NULL)
		*sizep = host.bar_size;
	if (flagsp != NULL)
		*flagsp = PCI_FLAGS_MEM_OKAY;
	return 0;
}

int
pci_mapreg_map(const struct pci_attach_args *pa, int reg, pcireg_t type,
    int flags, bus_space_tag_t *tagp, bus_space_handle_t *handlep,
    bus_addr_t *basep, bus_size_t *sizep)
{
	(void)pa;
	(void)type;
	(void)flags;
	if (reg != PCI_BAR(host.bar_index) || host.bar == NULL)
		return ENOENT;
	if (tagp != NULL)
		*tagp = &host_memt;
	if (handlep != NULL)
		*handlep = (bus_space_handle_t)(uintptr_t)host.bar;
	if (basep != NULL)
		*basep = 0;
	if (sizep != NULL)
		*sizep = host.bar_size;
	return 0;
}

int
pci_intr_map(const struct pci_attach_args *pa, pci_intr_handle_t *ihp)
{
	struct rump_intr_handle *ih;

	ih = kmem_zalloc(sizeof(*ih), KM_SLEEP);
	if (ih == NULL)
		return ENOMEM;
	ih->ih_line = pa->pa_intrline;
	*ihp = ih;
	return 0;
}

void *
pci_intr_establish_xname(pci_chipset_tag_t pc, pci_intr_handle_t ih,
    int level, int (*func)(void *), void *arg, const char *xname)
{
	(void)pc;
	(void)level;
	(void)xname;
	if (host.irq_handle < 0)
		return NULL;
	host.irq_func = func;
	host.irq_arg = arg;
	return ih;
}

void
pci_intr_disestablish(pci_chipset_tag_t pc, void *cookie)
{
	(void)pc;
	host.irq_func = NULL;
	host.irq_arg = NULL;
	if (cookie != NULL)
		kmem_free(cookie, sizeof(struct rump_intr_handle));
}

const char *
pci_intr_string(pci_chipset_tag_t pc, pci_intr_handle_t ih, char *buf,
    size_t len)
{
	(void)pc;
	snprintf(buf, len, "line %u", ((struct rump_intr_handle *)ih)->ih_line);
	return buf;
}

/* ---------------------------------------------------------------------- */
/* host back end                                                           */
/* ---------------------------------------------------------------------- */

int
rump_host_attach_backend(const char *name, const char *bus, unsigned int device,
    unsigned int function, unsigned int irq_line, struct rump_host_bar *bar,
    void *config, bus_size_t config_size)
{
	(void)bus;
	(void)device;
	(void)function;
	(void)irq_line;
	if (bar == NULL || bar->base == NULL)
		return EINVAL;
	host.bar = bar->base;
	host.bar_size = bar->size;
	host.config = config;
	host.config_size = config_size;
	host.irq_handle = -1;
	snprintf(host.xname, sizeof(host.xname), "%s", name);
	return 0;
}

void
rump_host_set_bar(int index)
{
	host.bar_index = index;
}

int
rump_host_bar_index(void)
{
	return host.bar_index;
}

volatile uint8_t *
rump_host_config_base(void)
{
	return host.config;
}

bus_size_t
rump_host_config_size(void)
{
	return host.config_size;
}

bool rump_host_trace;

int
rump_host_dma_sync(int handle, uint64_t offset, uint64_t len, int op)
{
	long result;

	result = raven_syscall6(RAVEN_SYSCALL_DMA_SYNC, handle, (long)offset,
	    (long)len, op, 0, 0);
	if (result < 0) {
		rump_host_printf("rump-vioif: dma sync handle=%d "
		    "offset=0x%lx len=%lu op=%d failed=%ld\n", handle,
		    (unsigned long)offset, (unsigned long)len, op, result);
		return -1;
	}
	return 0;
}

void
rump_host_set_irq_handle(int handle)
{
	host.irq_handle = handle;
}

int
rump_host_intr_establish(int (*func)(void *), void *arg)
{
	if (host.irq_handle < 0 || func == NULL || host.irq_func != NULL)
		return EINVAL;
	host.irq_func = func;
	host.irq_arg = arg;
	return 0;
}

int
rump_host_intr_wait(int timeout_ns)
{
	long delivered;

	if (host.irq_handle < 0)
		return -1;
	delivered = raven_syscall2(RAVEN_SYSCALL_IRQ_WAIT, host.irq_handle,
	    (long)timeout_ns);
	if (delivered < 0) {
		rump_host_printf("rump-host: irq wait handle=%d rc=%ld\n",
		    host.irq_handle, delivered);
		return 0;
	}
	if (delivered == 0)
		return 0;
	if (host.irq_func != NULL)
		(void)(*host.irq_func)(host.irq_arg);
	long ack = raven_syscall1(RAVEN_SYSCALL_IRQ_ACK, host.irq_handle);
	if (ack < 0)
		rump_host_printf("rump-host: irq ack handle=%d rc=%ld\n",
		    host.irq_handle, ack);
	if (rump_host_trace && host.irq_count == 0)
		rump_host_printf("rump-host: first IRQ dispatched handle=%d\n",
		    host.irq_handle);
	host.irq_count++;
	return 1;
}

int
rump_host_interrupts(void)
{
	return host.irq_count;
}

const char *
rump_host_device_name(void)
{
	return host.xname;
}
