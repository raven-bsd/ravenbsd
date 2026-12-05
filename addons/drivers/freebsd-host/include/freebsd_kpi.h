/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Minimal FreeBSD-shaped kernel API for the userland driver host.
 *
 * This header is first-party code.  It provides only the types, macros and
 * prototypes the unmodified FreeBSD sdhci/sdhci_pci driver calls.  The donor
 * driver headers (dev/mmc/bridge.h, dev/mmc/mmcreg.h, dev/mmc/mmcbrvar.h and
 * dev/sdhci/sdhci.h) are copied from the read-only FreeBSD checkout at build
 * time and are not part of the product tree.
 */

#ifndef _FREEBSD_KPI_H_
#define _FREEBSD_KPI_H_

#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>

typedef unsigned char u_char;
typedef unsigned short u_short;
typedef unsigned int u_int;
typedef unsigned long u_long;
typedef uint8_t u_int8_t;
typedef uint16_t u_int16_t;
typedef uint32_t u_int32_t;
typedef uint64_t u_int64_t;

#ifndef __unused
#define __unused __attribute__((unused))
#endif
#ifndef __used
#define __used __attribute__((used))
#endif
#ifndef __printflike
#define __printflike(fmt, arg) __attribute__((format(printf, fmt, arg)))
#endif
#ifndef __predict_true
#define __predict_true(x) __builtin_expect(!!(x), 1)
#endif
#ifndef __predict_false
#define __predict_false(x) __builtin_expect(!!(x), 0)
#endif
#define __diagused __unused
#define min(a, b) ((a) < (b) ? (a) : (b))
#define max(a, b) ((a) > (b) ? (a) : (b))
#define ulmin(a, b) min((u_long)(a), (u_long)(b))
#define howmany(x, y) (((x) + ((y) - 1)) / (y))

/* ---------------------------------------------------------------------- */
/* kobj: a single-class method table, enough for newbus and the interfaces */
/* ---------------------------------------------------------------------- */

typedef void (*kobjop_t)(void);
typedef struct kobj *kobj_t;
typedef struct kobj_class *kobj_class_t;
typedef struct kobj_ops *kobj_ops_t;
typedef struct kobjop_desc *kobjop_desc_t;

struct kobj_method {
	kobjop_desc_t desc;
	kobjop_t func;
};

typedef const struct kobj_method kobj_method_t;

struct kobj_class {
	const char *name;
	kobj_method_t *methods;
	size_t size;
};

struct kobj_ops {
	kobj_method_t *cache[256];
	kobj_class_t cls;
};

struct kobjop_desc {
	unsigned int id;
	kobj_method_t deflt;
};

struct kobj {
	kobj_ops_t ops;
};

kobj_method_t *kobj_lookup_method(kobj_class_t cls, kobj_method_t **cache,
    kobjop_desc_t desc);

#define KOBJMETHOD(NAME, FUNC) { &NAME##_desc, (kobjop_t)(FUNC) }
#define KOBJMETHOD_END { NULL, NULL }

/* ---------------------------------------------------------------------- */
/* newbus                                                                  */
/* ---------------------------------------------------------------------- */

struct device;
typedef struct device *device_t;
typedef struct kobj_class driver_t;
typedef struct kobj_class *devclass_t;
typedef const struct kobj_method device_method_t;

#define DEVMETHOD(name, func) { &name##_desc, (kobjop_t)(func) }
#define DEVMETHOD_END { NULL, NULL }
#define DEVICE_UNIT_ANY (-1)

struct device {
	struct kobj kobj;
	struct kobj_ops ops;
	const char *name;
	int unit;
	device_t parent;
	device_t child;
	device_t sibling;
	void *softc;
	void *ivars;
	const char *desc;
	char nameunit[64];
};

/* Device interface method descriptors (defined in src/kpi.c). */
extern struct kobjop_desc device_probe_desc;
extern struct kobjop_desc device_attach_desc;
extern struct kobjop_desc device_detach_desc;
extern struct kobjop_desc device_shutdown_desc;
extern struct kobjop_desc device_suspend_desc;
extern struct kobjop_desc device_resume_desc;
extern struct kobjop_desc bus_read_ivar_desc;
extern struct kobjop_desc bus_write_ivar_desc;

typedef int (*device_probe_t)(device_t);
typedef int (*device_attach_t)(device_t);
typedef int (*device_detach_t)(device_t);
typedef int (*device_shutdown_t)(device_t);
typedef int (*device_suspend_t)(device_t);
typedef int (*device_resume_t)(device_t);
typedef int (*bus_read_ivar_t)(device_t, device_t, int, uintptr_t *);
typedef int (*bus_write_ivar_t)(device_t, device_t, int, uintptr_t);

#define DEVICE_LOOKUP(dev, name) \
	kobj_lookup_method((dev)->kobj.ops->cls, NULL, &name##_desc)

device_t device_add_child(device_t dev, const char *name, int unit);
int device_delete_child(device_t parent, device_t child);
int device_probe_and_attach(device_t dev);
int device_probe(device_t dev);
int device_attach(device_t dev);
int device_detach(device_t dev);
int device_shutdown(device_t dev);
int device_suspend(device_t dev);
int device_resume(device_t dev);
device_t device_get_parent(device_t dev);
device_t device_find_child(device_t dev, const char *classname, int unit);
void *device_get_softc(device_t dev);
void *device_get_ivars(device_t dev);
void device_set_ivars(device_t dev, void *ivars);
void device_set_desc(device_t dev, const char *desc);
const char *device_get_desc(device_t dev);
const char *device_get_nameunit(device_t dev);
int device_get_unit(device_t dev);
void *device_get_softc(device_t dev);
int device_printf(device_t dev, const char *fmt, ...) __printflike(2, 3);
struct sysctl_ctx_list *device_get_sysctl_ctx(device_t dev);
struct sysctl_oid *device_get_sysctl_tree(device_t dev);

#define BUS_READ_IVAR(bus, child, which, val) \
	((bus_read_ivar_t)DEVICE_LOOKUP((bus), bus_read_ivar)->func)( \
	    (bus), (child), (which), (val))
#define BUS_WRITE_IVAR(bus, child, which, val) \
	((bus_write_ivar_t)DEVICE_LOOKUP((bus), bus_write_ivar)->func)( \
	    (bus), (child), (which), (val))

#define BUS_IVARS_PRIVATE 0x0
#define BUS_IVARS_ACPI 0x100

#define BUS_PROBE_SPECIFIC 0
#define BUS_PROBE_VENDOR (-10)
#define BUS_PROBE_DEFAULT (-20)
#define BUS_PROBE_LOW_PRIORITY (-40)
#define BUS_PROBE_GENERIC (-100)

#define KASSERT(cond, msg) do { \
	if (__predict_false(!(cond))) \
		printf("KASSERT %s:%d: %s\n", __FILE__, __LINE__, #cond); \
} while (0)

#define __BUS_ACCESSOR_COMMON(varp, var, ivarp, ivar, type)		\
	static inline bool varp##_has_##var(device_t dev)		\
	{								\
		uintptr_t v = 0;					\
		return (BUS_READ_IVAR(device_get_parent(dev), dev,	\
		    ivarp##_IVAR_##ivar, &v) == 0);			\
	}								\
	static inline void varp##_set_##var(device_t dev, type t)	\
	{								\
		uintptr_t v = (uintptr_t)t;				\
		int e __diagused;					\
		e = BUS_WRITE_IVAR(device_get_parent(dev), dev,		\
		    ivarp##_IVAR_##ivar, v);				\
		KASSERT(e == 0, ("ivar write failed"));			\
	}

#define __BUS_ACCESSOR(varp, var, ivarp, ivar, type)			\
	__BUS_ACCESSOR_COMMON(varp, var, ivarp, ivar, type)		\
	static inline type varp##_get_##var(device_t dev)		\
	{								\
		uintptr_t v = 0;					\
		int e __diagused;					\
		e = BUS_READ_IVAR(device_get_parent(dev), dev,		\
		    ivarp##_IVAR_##ivar, &v);				\
		KASSERT(e == 0, ("ivar read failed"));			\
		return ((type)v);					\
	}

/* ---------------------------------------------------------------------- */
/* Driver registration and modules                                         */
/* ---------------------------------------------------------------------- */

struct kobj_class;
void newbus_register_driver(struct kobj_class *driver);

#define DRIVER_MODULE(name, busname, drv, evh, arg) \
	struct kobj_class *const newbus_driver_##name = &(drv)
#define MODULE_DEPEND(name, mod, a, b, c) /* nothing */
#define MODULE_VERSION(name, ver) /* nothing */

/* ---------------------------------------------------------------------- */
/* mutexes                                                                */
/* ---------------------------------------------------------------------- */

struct mtx {
	int depth;
	const char *name;
};

#define MTX_DEF 0
#define MA_OWNED 1
#define MA_NOTOWNED 2

void mtx_init(struct mtx *m, const char *name, const char *type, int opts);
void mtx_lock(struct mtx *m);
void mtx_unlock(struct mtx *m);
void mtx_destroy(struct mtx *m);
void mtx_assert(struct mtx *m, int what);

/* ---------------------------------------------------------------------- */
/* callouts and taskqueues                                                 */
/* ---------------------------------------------------------------------- */

struct callout {
	void (*co_func)(void *);
	void *co_arg;
	int co_ticks;
	int co_active;
	struct mtx *co_mtx;
};

void callout_init(struct callout *c, int mpsafe);
void callout_init_mtx(struct callout *c, struct mtx *m, int flags);
void callout_reset(struct callout *c, int ticks, void (*fn)(void *), void *arg);
int callout_stop(struct callout *c);
int callout_drain(struct callout *c);

struct task {
	void (*ta_func)(void *, int);
	void *ta_context;
	int ta_pending;
	int ta_priority;
};

struct timeout_task {
	struct task tt_task;
	int tt_ticks;
};

struct taskqueue {
	int dummy;
};

#define TASK_INIT(task, priority, func, context) do { \
	(task)->ta_priority = (priority); \
	(task)->ta_func = (func); \
	(task)->ta_context = (context); \
	(task)->ta_pending = 0; \
} while (0)

#define TIMEOUT_TASK_INIT(queue, timeout_task, priority, func, context) do { \
	(timeout_task)->tt_ticks = 0; \
	TASK_INIT(&(timeout_task)->tt_task, (priority), (func), (context)); \
} while (0)

extern struct taskqueue *taskqueue_bus;

int taskqueue_enqueue(struct taskqueue *queue, struct task *task);
int taskqueue_enqueue_timeout(struct taskqueue *queue,
    struct timeout_task *timeout_task, int ticks);
void taskqueue_drain(struct taskqueue *queue, struct task *task);
void taskqueue_drain_timeout(struct taskqueue *queue,
    struct timeout_task *timeout_task);
void taskqueue_free(struct taskqueue *queue);

/* Executed by the host loop outside any driver lock. */
void host_pump(void);
int host_irq_dispatch(void);

/* ---------------------------------------------------------------------- */
/* memory and time                                                         */
/* ---------------------------------------------------------------------- */

struct malloc_type {
	int dummy;
};

extern struct malloc_type M_DEVBUF[1];
#define M_WAITOK 0x0000
#define M_NOWAIT 0x0001
#define M_ZERO 0x0100

void *fdh_malloc(size_t size, struct malloc_type *type, int flags);
void fdh_free(void *ptr, struct malloc_type *type);
void *contigmalloc(size_t size, struct malloc_type *type, int flags,
    uintptr_t low, uintptr_t high, size_t alignment, size_t boundary);

#define malloc(size, type, flags) fdh_malloc((size), (type), (flags))
#define free(ptr, type) fdh_free((ptr), (type))

#define hz 1000
extern int bootverbose;
extern int dumping;
extern int maxphys;

void DELAY(unsigned int us);
void fdh_delay_us(unsigned long us);
int msleep(void *chan, struct mtx *mtx, int pri, const char *wmesg, int timo);
void wakeup(void *chan);
void panic(const char *fmt, ...) __printflike(1, 2);

/* ---------------------------------------------------------------------- */
/* bus space, resources, DMA                                              */
/* ---------------------------------------------------------------------- */

typedef uint64_t bus_addr_t;
typedef uint64_t bus_size_t;
typedef uint64_t rman_res_t;
typedef uint64_t bus_space_tag_t;
typedef uint64_t bus_space_handle_t;
typedef struct bus_dma_tag *bus_dma_tag_t;
typedef struct bus_dmamap *bus_dmamap_t;

#define SYS_RES_IRQ 1
#define SYS_RES_MEMORY 3

#define RF_ACTIVE 0x0002
#define RF_SHAREABLE 0x0004

#define BUS_SPACE_MAXADDR_32BIT 0xFFFFFFFFULL
#define BUS_SPACE_MAXADDR 0xFFFFFFFFFFFFFFFFULL
#define BUS_SPACE_BARRIER_READ 0x01
#define BUS_SPACE_BARRIER_WRITE 0x02

#define INTR_TYPE_MISC 16
#define INTR_MPSAFE 512

struct resource {
	int type;
	int rid;
	rman_res_t start;
	rman_res_t count;
	volatile uint8_t *vaddr;
	void (*handler)(void *);
	void *arg;
};

struct resource *bus_alloc_resource_any(device_t dev, int type, int *rid,
    u_int flags);
int bus_release_resource(device_t dev, int type, int rid, struct resource *r);
int bus_setup_intr(device_t dev, struct resource *r, int flags,
    void (*filter)(void *), void (*handler)(void *), void *arg,
    void **cookiep);
int bus_teardown_intr(device_t dev, struct resource *r, void *cookie);
rman_res_t rman_get_rid(struct resource *r);
bus_dma_tag_t bus_get_dma_tag(device_t dev);
void bus_topo_lock(void);
void bus_topo_unlock(void);
int bus_generic_suspend(device_t dev);
int bus_generic_resume(device_t dev);

#define bus_barrier(r, o, l, f) __sync_synchronize()
#define bus_read_1(r, o) \
	(*(volatile uint8_t *)((r)->vaddr + (o)))
#define bus_read_2(r, o) \
	(*(volatile uint16_t *)((r)->vaddr + (o)))
#define bus_read_4(r, o) \
	(*(volatile uint32_t *)((r)->vaddr + (o)))
#define bus_write_1(r, o, v) \
	(*(volatile uint8_t *)((r)->vaddr + (o)) = (uint8_t)(v))
#define bus_write_2(r, o, v) \
	(*(volatile uint16_t *)((r)->vaddr + (o)) = (uint16_t)(v))
#define bus_write_4(r, o, v) \
	(*(volatile uint32_t *)((r)->vaddr + (o)) = (uint32_t)(v))
void bus_read_multi_stream_4(struct resource *r, bus_size_t off,
    uint32_t *data, bus_size_t count);
void bus_write_multi_stream_4(struct resource *r, bus_size_t off,
    uint32_t *data, bus_size_t count);

typedef struct bus_dma_segment {
	bus_addr_t ds_addr;
	bus_size_t ds_len;
} bus_dma_segment_t;

typedef void bus_dmamap_callback_t(void *, bus_dma_segment_t *, int, int);
typedef void bus_dma_filter_t(void *, bus_addr_t);
typedef int bus_dma_lock_t(void *, int);

#define BUS_DMA_WAITOK 0x00
#define BUS_DMA_NOWAIT 0x01
#define BUS_DMA_ALLOCNOW 0x02
#define BUS_DMASYNC_PREREAD 1
#define BUS_DMASYNC_POSTREAD 2
#define BUS_DMASYNC_PREWRITE 4
#define BUS_DMASYNC_POSTWRITE 8

/* Raven `DMA_SYNC` operations (contract C22, raw syscall 0x77). */
#define FDH_DMA_SYNC_TO_DEVICE 1
#define FDH_DMA_SYNC_FROM_DEVICE 2
#define FDH_DMA_SYNC_BIDIRECTIONAL 3

int bus_dma_tag_create(bus_dma_tag_t parent, bus_size_t alignment,
    bus_addr_t boundary, bus_addr_t lowaddr, bus_addr_t highaddr,
    bus_dma_filter_t *filtfunc, void *filtfuncarg, bus_size_t maxsize,
    int nsegments, bus_size_t maxsegsz, int flags, bus_dma_lock_t *lockfunc,
    void *lockfuncarg, bus_dma_tag_t *dmat);
int bus_dma_tag_destroy(bus_dma_tag_t dmat);
int bus_dmamem_alloc(bus_dma_tag_t dmat, void **vaddr, int flags,
    bus_dmamap_t *mapp);
void bus_dmamem_free(bus_dma_tag_t dmat, void *vaddr, bus_dmamap_t map);
int bus_dmamap_load(bus_dma_tag_t dmat, bus_dmamap_t map, void *buf,
    bus_size_t buflen, bus_dmamap_callback_t *callback, void *callback_arg,
    int flags);
void bus_dmamap_unload(bus_dma_tag_t dmat, bus_dmamap_t dmamap);
void bus_dmamap_sync(bus_dma_tag_t dmat, bus_dmamap_t dmamap,
    int op);

/* ---------------------------------------------------------------------- */
/* PCI                                                                     */
/* ---------------------------------------------------------------------- */

#define PCIR_BAR(x) (0x10 + (x) * 4)
#define PCIC_BASEPERIPH 0x08
#define PCIS_BASEPERIPH_SDHC 0x05

uint32_t pci_read_config(device_t dev, int reg, int width);
void pci_write_config(device_t dev, int reg, uint32_t val, int width);
uint16_t pci_get_vendor(device_t dev);
uint16_t pci_get_device(device_t dev);
uint16_t pci_get_subvendor(device_t dev);
uint8_t pci_get_class(device_t dev);
uint8_t pci_get_subclass(device_t dev);
int pci_alloc_msi(device_t dev, int *count);
void pci_release_msi(device_t dev);
int pci_enable_busmaster(device_t dev);

/* ---------------------------------------------------------------------- */
/* sysctl and sbuf                                                         */
/* ---------------------------------------------------------------------- */

struct sysctl_oid {
	int dummy;
};
struct sysctl_oid_list {
	int dummy;
};
struct sysctl_ctx_list {
	int dummy;
};
struct sysctl_req {
	int dummy;
};

#define OID_AUTO (-1)
#define CTLFLAG_RD 0x1
#define CTLFLAG_WR 0x2
#define CTLFLAG_RW (CTLFLAG_RD | CTLFLAG_WR)
#define CTLFLAG_RWTUN 0x4
#define CTLFLAG_RDTUN 0x8
#define CTLFLAG_MPSAFE 0x10
#define CTLTYPE_STRING 0x100

#define SYSCTL_DECL(name) extern struct sysctl_oid name
#define SYSCTL_NODE(parent, nbr, name, access, handler, descr) \
	struct sysctl_oid parent##_##name = { 0 }
#define SYSCTL_INT(parent, nbr, name, access, ptr, val, descr) \
	static struct sysctl_oid sysctl_##name##_oid __unused = { 0 }
#define SYSCTL_UINT(parent, nbr, name, access, ptr, val, descr) \
	static struct sysctl_oid sysctl_##name##_oid __unused = { 0 }
#define SYSCTL_ADD_INT(ctx, list, nbr, name, access, ptr, val, descr) \
	((struct sysctl_oid *)0)
#define SYSCTL_ADD_UINT(ctx, list, nbr, name, access, ptr, val, descr) \
	((struct sysctl_oid *)0)
#define SYSCTL_ADD_NODE(ctx, list, nbr, name, access, handler, descr) \
	((struct sysctl_oid *)0)
#define SYSCTL_ADD_PROC(ctx, list, nbr, name, access, arg, len, handler, fmt, descr) \
	((struct sysctl_oid *)0)
#define SYSCTL_CHILDREN(oid) ((struct sysctl_oid_list *)0)
#define SYSCTL_HANDLER_ARGS \
	struct sysctl_oid *oidp __unused, void *arg1 __unused, \
	intptr_t arg2 __unused, struct sysctl_req *req __unused

typedef int sbuf_drain_func(void *, const char *, int);

struct sbuf {
	char buf[8192];
	int len;
	int size;
	int finished;
	sbuf_drain_func *drain;
	void *drain_arg;
};

struct sbuf *sbuf_new(struct sbuf *s, char *buf, int length, int flags);
struct sbuf *sbuf_new_for_sysctl(struct sbuf *s, char *buf, int length,
    struct sysctl_req *req);
void sbuf_set_drain(struct sbuf *s, sbuf_drain_func *func, void *arg);
int sbuf_printf_drain(void *arg, const char *data, int len);
int sbuf_printf(struct sbuf *s, const char *fmt, ...) __printflike(2, 3);
int sbuf_vprintf(struct sbuf *s, const char *fmt, va_list ap);
int sbuf_putc(struct sbuf *s, int c);
int sbuf_finish(struct sbuf *s);
void sbuf_delete(struct sbuf *s);

#define SBUF_NOWAIT 0x01
#define SBUF_AUTOEXTEND 0x02

/* Configured by the host process before newbus creation. */
void fdh_shim_configure(uintptr_t bar, size_t bar_len, uintptr_t config,
    size_t config_len, uintptr_t dma, uint64_t dma_bus, size_t dma_len,
    int dma_handle, int irq_handle, int irq_line);
int fdh_shim_irq_handle(void);
/* `DMA_SYNC` (raw 0x77, contract C22) over the host DMA window. */
int fdh_host_dma_sync(int handle, unsigned long offset, unsigned long len,
    unsigned int op);
unsigned long long fdh_now_us(void);
void fdh_host_write(const char *bytes, unsigned long len);
int fdh_printf(const char *fmt, ...) __printflike(1, 2);
int fdh_vprintf(const char *fmt, va_list ap);

/* The FreeBSD kernel printf goes to the Raven debug console. */
#define printf(...) fdh_printf(__VA_ARGS__)

#endif /* _FREEBSD_KPI_H_ */
