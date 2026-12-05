/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * FreeBSD-shaped kernel shim for the userland sdhci host.
 *
 * The unmodified FreeBSD sdhci.c and sdhci_pci.c call the kernel API below.
 * Every function here is the host side of that contract; it maps newbus,
 * bus_space, PCI, DMA, IRQ, mutex, callout and taskqueue calls onto the
 * resources the Raven driver contract transferred to this process.  The
 * driver source itself is not modified.
 */

#include <freebsd_kpi.h>
#include <sdhci_if.h>

#include <errno.h>

/* ---------------------------------------------------------------------- */
/* Driver register                                                         */
/* ---------------------------------------------------------------------- */

#define FDH_MAX_DRIVERS 8

static struct kobj_class *fdh_drivers[FDH_MAX_DRIVERS];
static int fdh_driver_count;

void
newbus_register_driver(struct kobj_class *driver)
{
	if (driver == NULL || fdh_driver_count >= FDH_MAX_DRIVERS)
		return;
	fdh_drivers[fdh_driver_count++] = driver;
}

static struct kobj_class *
fdh_driver_lookup(const char *name)
{
	int i;

	for (i = 0; i < fdh_driver_count; i++) {
		if (strcmp(fdh_drivers[i]->name, name) == 0)
			return (fdh_drivers[i]);
	}
	return (NULL);
}

kobj_method_t *
kobj_lookup_method(kobj_class_t cls, kobj_method_t **cache, kobjop_desc_t desc)
{
	kobj_method_t *method;

	(void)cache;
	if (cls != NULL) {
		for (method = cls->methods;
		    method != NULL && method->desc != NULL; method++) {
			if (method->desc == desc)
				return (method);
		}
	}
	return ((kobj_method_t *)&desc->deflt);
}

/* ---------------------------------------------------------------------- */
/* Device interface descriptors and defaults                               */
/* ---------------------------------------------------------------------- */

extern int sdhci_generic_read_ivar(device_t, device_t, int, uintptr_t *);
extern uint32_t sdhci_generic_min_freq(device_t, struct sdhci_slot *);
extern bool sdhci_generic_get_card_present(device_t, struct sdhci_slot *);
extern void sdhci_generic_reset(device_t, struct sdhci_slot *, uint8_t);

static int host_platform_will_handle(device_t dev, struct sdhci_slot *slot)
{
	(void)dev;
	(void)slot;
	return (0);
}

static void host_platform_start_transfer(device_t dev, struct sdhci_slot *slot,
    uint32_t *intmask)
{
	(void)dev;
	(void)slot;
	(void)intmask;
}

static void host_platform_finish_transfer(device_t dev,
    struct sdhci_slot *slot)
{
	(void)dev;
	(void)slot;
}

static void host_null_set_uhs_timing(device_t dev, struct sdhci_slot *slot)
{
	(void)dev;
	(void)slot;
}

static int host_null_set_clock(device_t dev, struct sdhci_slot *slot, int clock)
{
	(void)dev;
	(void)slot;
	return (clock);
}

static int host_null_switch_vccq(device_t dev, device_t reqdev)
{
	(void)dev;
	(void)reqdev;
	return (0);
}

static int host_null_tune(device_t dev, device_t reqdev, bool hs400)
{
	(void)dev;
	(void)reqdev;
	(void)hs400;
	return (0);
}

static int host_null_retune(device_t dev, device_t reqdev, bool reset)
{
	(void)dev;
	(void)reqdev;
	(void)reset;
	return (0);
}

struct kobjop_desc device_probe_desc = { 1, { NULL, NULL } };
struct kobjop_desc device_attach_desc = { 2, { NULL, NULL } };
struct kobjop_desc device_detach_desc = { 3, { NULL, NULL } };
struct kobjop_desc device_shutdown_desc = { 4, { NULL, NULL } };
struct kobjop_desc device_suspend_desc = { 5, { NULL, NULL } };
struct kobjop_desc device_resume_desc = { 6, { NULL, NULL } };
struct kobjop_desc bus_read_ivar_desc = { 7, { NULL, NULL } };
struct kobjop_desc bus_write_ivar_desc = { 8, { NULL, NULL } };

struct kobjop_desc sdhci_read_1_desc = { 16, { NULL, NULL } };
struct kobjop_desc sdhci_read_2_desc = { 17, { NULL, NULL } };
struct kobjop_desc sdhci_read_4_desc = { 18, { NULL, NULL } };
struct kobjop_desc sdhci_read_multi_4_desc = { 19, { NULL, NULL } };
struct kobjop_desc sdhci_write_1_desc = { 20, { NULL, NULL } };
struct kobjop_desc sdhci_write_2_desc = { 21, { NULL, NULL } };
struct kobjop_desc sdhci_write_4_desc = { 22, { NULL, NULL } };
struct kobjop_desc sdhci_write_multi_4_desc = { 23, { NULL, NULL } };
struct kobjop_desc sdhci_platform_will_handle_desc =
    { 24, { NULL, (kobjop_t)host_platform_will_handle } };
struct kobjop_desc sdhci_platform_start_transfer_desc =
    { 25, { NULL, (kobjop_t)host_platform_start_transfer } };
struct kobjop_desc sdhci_platform_finish_transfer_desc =
    { 26, { NULL, (kobjop_t)host_platform_finish_transfer } };
struct kobjop_desc sdhci_min_freq_desc =
    { 27, { NULL, (kobjop_t)sdhci_generic_min_freq } };
struct kobjop_desc sdhci_get_card_present_desc =
    { 28, { NULL, (kobjop_t)sdhci_generic_get_card_present } };
struct kobjop_desc sdhci_set_uhs_timing_desc =
    { 29, { NULL, (kobjop_t)host_null_set_uhs_timing } };
struct kobjop_desc sdhci_set_clock_desc =
    { 30, { NULL, (kobjop_t)host_null_set_clock } };
struct kobjop_desc sdhci_reset_desc =
    { 31, { NULL, (kobjop_t)sdhci_generic_reset } };

struct kobjop_desc mmcbr_update_ios_desc = { 40, { NULL, NULL } };
struct kobjop_desc mmcbr_switch_vccq_desc =
    { 41, { NULL, (kobjop_t)host_null_switch_vccq } };
struct kobjop_desc mmcbr_tune_desc =
    { 42, { NULL, (kobjop_t)host_null_tune } };
struct kobjop_desc mmcbr_retune_desc =
    { 43, { NULL, (kobjop_t)host_null_retune } };
struct kobjop_desc mmcbr_request_desc = { 44, { NULL, NULL } };
struct kobjop_desc mmcbr_get_ro_desc = { 45, { NULL, NULL } };
struct kobjop_desc mmcbr_acquire_host_desc = { 46, { NULL, NULL } };
struct kobjop_desc mmcbr_release_host_desc = { 47, { NULL, NULL } };

/* Stub for the mmc bridge driver class referenced by MMC_DECLARE_BRIDGE. */
driver_t mmc_driver = { "mmc", NULL, 0 };

/* ---------------------------------------------------------------------- */
/* newbus                                                                  */
/* ---------------------------------------------------------------------- */

static void
fdh_nameunit(struct device *dev)
{
	if (dev->nameunit[0] == '\0')
		snprintf(dev->nameunit, sizeof(dev->nameunit), "%s%d",
		    dev->name, dev->unit);
}

device_t
device_add_child(device_t parent, const char *name, int unit)
{
	struct device *dev;

	dev = calloc(1, sizeof(*dev));
	if (dev == NULL)
		return (NULL);
	dev->name = name;
	dev->unit = unit;
	dev->parent = parent;
	dev->ops.cls = NULL;
	dev->kobj.ops = &dev->ops;
	fdh_nameunit(dev);

	if (name != NULL) {
		struct kobj_class *cls = fdh_driver_lookup(name);

		if (cls != NULL) {
			dev->ops.cls = cls;
			if (cls->size != 0) {
				dev->softc = calloc(1, cls->size);
				if (dev->softc == NULL) {
					fdh_free(dev, NULL);
					return (NULL);
				}
			}
		}
	}
	if (parent != NULL) {
		dev->sibling = parent->child;
		parent->child = dev;
	}
	return (dev);
}

device_t
device_find_child(device_t dev, const char *classname, int unit)
{
	device_t child;

	for (child = dev->child; child != NULL; child = child->sibling) {
		if (strcmp(child->name, classname) == 0 &&
		    (unit == DEVICE_UNIT_ANY || child->unit == unit))
			return (child);
	}
	return (NULL);
}

int
device_delete_child(device_t parent, device_t child)
{
	device_t *link;

	for (link = &parent->child; *link != NULL; link = &(*link)->sibling) {
		if (*link == child) {
			*link = child->sibling;
			fdh_free(child->softc, NULL);
			fdh_free(child, NULL);
			return (0);
		}
	}
	return (ENOENT);
}

int
device_probe(device_t dev)
{
	kobj_method_t *method;

	if (dev->kobj.ops->cls == NULL)
		return (ENXIO);
	method = kobj_lookup_method(dev->kobj.ops->cls, NULL,
	    &device_probe_desc);
	if (method->func == NULL)
		return (ENXIO);
	return (((device_probe_t)method->func)(dev));
}

int
device_attach(device_t dev)
{
	kobj_method_t *method;

	if (dev->kobj.ops->cls == NULL)
		return (0);
	method = kobj_lookup_method(dev->kobj.ops->cls, NULL,
	    &device_attach_desc);
	if (method->func == NULL)
		return (0);
	return (((device_attach_t)method->func)(dev));
}

int
device_probe_and_attach(device_t dev)
{
	int error;

	if (dev->kobj.ops->cls == NULL)
		return (0);
	error = device_probe(dev);
	if (error > 0)
		return (error);
	if (error < 0)
		error = 0;
	return (device_attach(dev));
}

int
device_detach(device_t dev)
{
	kobj_method_t *method;

	if (dev->kobj.ops->cls == NULL)
		return (0);
	method = kobj_lookup_method(dev->kobj.ops->cls, NULL,
	    &device_detach_desc);
	if (method->func == NULL)
		return (0);
	return (((device_detach_t)method->func)(dev));
}

int
device_shutdown(device_t dev)
{
	kobj_method_t *method;

	if (dev->kobj.ops->cls == NULL)
		return (0);
	method = kobj_lookup_method(dev->kobj.ops->cls, NULL,
	    &device_shutdown_desc);
	if (method->func == NULL)
		return (0);
	return (((device_shutdown_t)method->func)(dev));
}

int
device_suspend(device_t dev)
{
	kobj_method_t *method;

	if (dev->kobj.ops->cls == NULL)
		return (0);
	method = kobj_lookup_method(dev->kobj.ops->cls, NULL,
	    &device_suspend_desc);
	if (method->func == NULL)
		return (0);
	return (((device_suspend_t)method->func)(dev));
}

int
device_resume(device_t dev)
{
	kobj_method_t *method;

	if (dev->kobj.ops->cls == NULL)
		return (0);
	method = kobj_lookup_method(dev->kobj.ops->cls, NULL,
	    &device_resume_desc);
	if (method->func == NULL)
		return (0);
	return (((device_resume_t)method->func)(dev));
}

device_t
device_get_parent(device_t dev)
{
	return (dev->parent);
}

void *
device_get_softc(device_t dev)
{
	return (dev->softc);
}

void *
device_get_ivars(device_t dev)
{
	return (dev->ivars);
}

void
device_set_ivars(device_t dev, void *ivars)
{
	dev->ivars = ivars;
}

void
device_set_desc(device_t dev, const char *desc)
{
	dev->desc = desc;
}

const char *
device_get_desc(device_t dev)
{
	return (dev->desc);
}

const char *
device_get_nameunit(device_t dev)
{
	fdh_nameunit(dev);
	return (dev->nameunit);
}

int
device_get_unit(device_t dev)
{
	return (dev->unit);
}

int
device_printf(device_t dev, const char *fmt, ...)
{
	va_list ap;
	int error;

	fdh_printf("%s: ", device_get_nameunit(dev));
	va_start(ap, fmt);
	error = fdh_vprintf(fmt, ap);
	va_end(ap);
	return (error);
}

struct sysctl_ctx_list *
device_get_sysctl_ctx(device_t dev)
{
	(void)dev;
	return (NULL);
}

struct sysctl_oid *
device_get_sysctl_tree(device_t dev)
{
	(void)dev;
	return (NULL);
}

int
bus_generic_suspend(device_t dev)
{
	(void)dev;
	return (0);
}

int
bus_generic_resume(device_t dev)
{
	(void)dev;
	return (0);
}

void
bus_topo_lock(void)
{
}

void
bus_topo_unlock(void)
{
}

/* ---------------------------------------------------------------------- */
/* Mutexes                                                                 */
/* ---------------------------------------------------------------------- */

void
mtx_init(struct mtx *m, const char *name, const char *type, int opts)
{
	(void)type;
	(void)opts;
	m->depth = 0;
	m->name = name;
}

void
mtx_lock(struct mtx *m)
{
	m->depth++;
}

void
mtx_unlock(struct mtx *m)
{
	if (m->depth > 0)
		m->depth--;
}

void
mtx_destroy(struct mtx *m)
{
	m->depth = 0;
}

void
mtx_assert(struct mtx *m, int what)
{
	if (what == MA_OWNED && m->depth <= 0)
		printf("mtx_assert: %s not owned\n", m->name);
	if (what == MA_NOTOWNED && m->depth > 0)
		printf("mtx_assert: %s unexpectedly owned\n", m->name);
}

/* ---------------------------------------------------------------------- */
/* Time, memory and panic                                                  */
/* ---------------------------------------------------------------------- */

int bootverbose;
int dumping;
int maxphys = 128 * 1024;
struct malloc_type M_DEVBUF[1];

void
fdh_delay_us(unsigned long us)
{
	/* Provided by the host process through the nanosleep syscall. */
	extern void fdh_host_sleep_us(unsigned long);
	fdh_host_sleep_us(us);
}

void
DELAY(unsigned int us)
{
	fdh_delay_us(us);
}

int
msleep(void *chan, struct mtx *mtx, int pri, const char *wmesg, int timo)
{
	(void)chan;
	(void)mtx;
	(void)pri;
	(void)wmesg;
	(void)timo;
	return (0);
}

void
wakeup(void *chan)
{
	(void)chan;
}

void
panic(const char *fmt, ...)
{
	va_list ap;

	printf("panic: ");
	va_start(ap, fmt);
	vprintf(fmt, ap);
	va_end(ap);
	printf("\n");
	exit(2);
}

int
fdh_vprintf(const char *fmt, va_list ap)
{
	char buf[512];
	int written;

	written = vsnprintf(buf, sizeof(buf), fmt, ap);
	if (written < 0)
		return (written);
	if ((size_t)written >= sizeof(buf))
		written = (int)sizeof(buf) - 1;
	fdh_host_write(buf, (unsigned long)written);
	return (written);
}

int
fdh_printf(const char *fmt, ...)
{
	va_list ap;
	int written;

	va_start(ap, fmt);
	written = fdh_vprintf(fmt, ap);
	va_end(ap);
	return (written);
}

void *
fdh_malloc(size_t size, struct malloc_type *type, int flags)
{
	(void)type;
	(void)flags;
	return (calloc(1, size));
}

void
fdh_free(void *ptr, struct malloc_type *type)
{
	(void)type;
	if (ptr != NULL)
		(void)realloc(ptr, 0);
}

void *
contigmalloc(size_t size, struct malloc_type *type, int flags, uintptr_t low,
    uintptr_t high, size_t alignment, size_t boundary)
{
	(void)type;
	(void)flags;
	(void)low;
	(void)high;
	(void)alignment;
	(void)boundary;
	return (calloc(1, size));
}

/* ---------------------------------------------------------------------- */
/* Callouts and taskqueues                                                 */
/* ---------------------------------------------------------------------- */

static struct resource fdh_bar_resource;
static struct resource fdh_irq_resource;
static volatile uint8_t *fdh_config;
static bus_size_t fdh_config_len;

#define FDH_CALLOUTS 8
#define FDH_TASKS 16
#define FDH_TIMED 8

struct fdh_calout_entry {
	struct callout *callout;
	unsigned long long deadline_us;
	int active;
};

struct fdh_timed_entry {
	struct timeout_task *task;
	int ticks;
	int active;
};

static struct fdh_calout_entry fdh_callouts[FDH_CALLOUTS];
static struct fdh_timed_entry fdh_timed[FDH_TIMED];
static struct task *fdh_tasks[FDH_TASKS];
static int fdh_task_count;

struct taskqueue fdh_taskqueue;
struct taskqueue *taskqueue_bus = &fdh_taskqueue;

void
callout_init(struct callout *c, int mpsafe)
{
	(void)mpsafe;
	memset(c, 0, sizeof(*c));
}

void
callout_init_mtx(struct callout *c, struct mtx *m, int flags)
{
	(void)flags;
	memset(c, 0, sizeof(*c));
	c->co_mtx = m;
}

void
callout_reset(struct callout *c, int ticks, void (*fn)(void *), void *arg)
{
	int i;

	c->co_func = fn;
	c->co_arg = arg;
	c->co_ticks = ticks;
	c->co_active = 1;
	for (i = 0; i < FDH_CALLOUTS; i++) {
		if (fdh_callouts[i].active &&
		    fdh_callouts[i].callout == c) {
			fdh_callouts[i].deadline_us =
			    fdh_now_us() + (unsigned long long)ticks * 1000ULL;
			return;
		}
	}
	for (i = 0; i < FDH_CALLOUTS; i++) {
		if (!fdh_callouts[i].active) {
			fdh_callouts[i].callout = c;
			fdh_callouts[i].deadline_us =
			    fdh_now_us() + (unsigned long long)ticks * 1000ULL;
			fdh_callouts[i].active = 1;
			return;
		}
	}
}

int
callout_stop(struct callout *c)
{
	int i, was = c->co_active;

	c->co_active = 0;
	for (i = 0; i < FDH_CALLOUTS; i++) {
		if (fdh_callouts[i].active &&
		    fdh_callouts[i].callout == c)
			fdh_callouts[i].active = 0;
	}
	return (was);
}

int
callout_drain(struct callout *c)
{
	return (callout_stop(c));
}

int
taskqueue_enqueue(struct taskqueue *queue, struct task *task)
{
	(void)queue;
	if (fdh_task_count < FDH_TASKS)
		fdh_tasks[fdh_task_count++] = task;
	return (0);
}

int
taskqueue_enqueue_timeout(struct taskqueue *queue,
    struct timeout_task *timeout_task, int ticks)
{
	int i;

	(void)queue;
	timeout_task->tt_ticks = ticks;
	for (i = 0; i < FDH_TIMED; i++) {
		if (!fdh_timed[i].active) {
			fdh_timed[i].task = timeout_task;
			fdh_timed[i].ticks = ticks;
			fdh_timed[i].active = 1;
			return (0);
		}
	}
	return (0);
}

void
taskqueue_drain(struct taskqueue *queue, struct task *task)
{
	int i;

	(void)queue;
	for (i = 0; i < fdh_task_count; i++) {
		if (fdh_tasks[i] == task) {
			fdh_tasks[i] = fdh_tasks[fdh_task_count - 1];
			fdh_task_count--;
			return;
		}
	}
}

void
taskqueue_drain_timeout(struct taskqueue *queue,
    struct timeout_task *timeout_task)
{
	int i;

	(void)queue;
	for (i = 0; i < FDH_TIMED; i++) {
		if (fdh_timed[i].active &&
		    fdh_timed[i].task == timeout_task)
			fdh_timed[i].active = 0;
	}
}

void
taskqueue_free(struct taskqueue *queue)
{
	(void)queue;
}

void
host_pump(void)
{
	unsigned long long now;
	int i;

	for (i = 0; i < FDH_CALLOUTS; i++) {
		if (!fdh_callouts[i].active)
			continue;
		now = fdh_now_us();
		if (now >= fdh_callouts[i].deadline_us) {
			struct callout *c = fdh_callouts[i].callout;

			fdh_callouts[i].active = 0;
			c->co_active = 0;
			if (c->co_func != NULL)
				c->co_func(c->co_arg);
		}
	}
	for (i = 0; i < FDH_TIMED; i++) {
		if (!fdh_timed[i].active)
			continue;
		if (fdh_timed[i].ticks-- <= 0) {
			struct task *task = &fdh_timed[i].task->tt_task;

			fdh_timed[i].active = 0;
			taskqueue_enqueue(&fdh_taskqueue, task);
		}
	}
	while (fdh_task_count > 0) {
		struct task *task = fdh_tasks[--fdh_task_count];

		if (task->ta_func != NULL)
			task->ta_func(task->ta_context, 0);
	}
}

int
host_irq_dispatch(void)
{
	if (fdh_irq_resource.handler == NULL)
		return (0);
	fdh_irq_resource.handler(fdh_irq_resource.arg);
	return (1);
}

/* ---------------------------------------------------------------------- */
/* Resources, bus space, IRQ and DMA                                       */
/* ---------------------------------------------------------------------- */

static struct resource fdh_bar_resource;
static struct resource fdh_irq_resource;
static volatile uint8_t *fdh_bar;
static bus_size_t fdh_bar_len;
static volatile uint8_t *fdh_config;
static bus_size_t fdh_config_len;
static uintptr_t fdh_dma_vaddr;static uint64_t fdh_dma_bus;
static bus_size_t fdh_dma_len;
static bus_size_t fdh_dma_used;
static int fdh_dma_handle = -1;
static int fdh_irq_handle = -1;
static int fdh_irq_line;

struct bus_dma_tag {
	bus_size_t alignment;
	bus_size_t maxsize;
};

struct bus_dmamap {
	void *vaddr;
	uint64_t bus_addr;
	bus_size_t offset;
	bus_size_t len;
};

static struct bus_dma_tag fdh_dma_tag;
static struct bus_dmamap fdh_dma_map;

void
fdh_shim_configure(uintptr_t bar, size_t bar_len, uintptr_t config,
    size_t config_len, uintptr_t dma, uint64_t dma_bus, size_t dma_len,
    int dma_handle, int irq_handle, int irq_line)
{
	memset(&fdh_bar_resource, 0, sizeof(fdh_bar_resource));
	memset(&fdh_irq_resource, 0, sizeof(fdh_irq_resource));
	fdh_bar = (volatile uint8_t *)bar;
	fdh_bar_len = bar_len;
	fdh_config = (volatile uint8_t *)config;
	fdh_config_len = config_len;
	fdh_dma_vaddr = dma;
	fdh_dma_bus = dma_bus;
	fdh_dma_len = dma_len;
	fdh_dma_used = 0;
	fdh_dma_handle = dma_handle;
	/* The driver's SDMA bounce buffer must fit the DMA window. */
	maxphys = (int)(dma_len < 128 * 1024 ? dma_len : 128 * 1024);
	fdh_irq_handle = irq_handle;
	fdh_irq_line = irq_line;
	fdh_bar_resource.type = SYS_RES_MEMORY;
	fdh_bar_resource.rid = 0;
	fdh_bar_resource.start = 0;
	fdh_bar_resource.count = bar_len;
	fdh_bar_resource.vaddr = fdh_bar;
	fdh_irq_resource.type = SYS_RES_IRQ;
	fdh_irq_resource.rid = 0;
	fdh_irq_resource.start = irq_line;
	fdh_irq_resource.count = 1;
}

int
fdh_shim_irq_handle(void)
{
	return (fdh_irq_handle);
}

struct resource *
bus_alloc_resource_any(device_t dev, int type, int *rid, u_int flags)
{
	(void)dev;
	(void)flags;
	if (type == SYS_RES_MEMORY) {
		*rid = fdh_bar_resource.rid;
		return (&fdh_bar_resource);
	}
	if (type == SYS_RES_IRQ) {
		*rid = fdh_irq_resource.rid;
		return (&fdh_irq_resource);
	}
	return (NULL);
}

int
bus_release_resource(device_t dev, int type, int rid, struct resource *r)
{
	(void)dev;
	(void)type;
	(void)rid;
	(void)r;
	return (0);
}

int
bus_setup_intr(device_t dev, struct resource *r, int flags,
    void (*filter)(void *), void (*handler)(void *), void *arg,
    void **cookiep)
{
	(void)dev;
	(void)flags;
	(void)filter;
	r->handler = handler;
	r->arg = arg;
	*cookiep = r;
	return (0);
}

int
bus_teardown_intr(device_t dev, struct resource *r, void *cookie)
{
	(void)dev;
	(void)cookie;
	r->handler = NULL;
	r->arg = NULL;
	return (0);
}

rman_res_t
rman_get_rid(struct resource *r)
{
	return (r->rid);
}

void
bus_read_multi_stream_4(struct resource *r, bus_size_t off, uint32_t *data,
    bus_size_t count)
{
	bus_size_t i;

	for (i = 0; i < count; i++)
		data[i] = *(volatile uint32_t *)(r->vaddr + off);
}

void
bus_write_multi_stream_4(struct resource *r, bus_size_t off, uint32_t *data,
    bus_size_t count)
{
	bus_size_t i;

	for (i = 0; i < count; i++)
		*(volatile uint32_t *)(r->vaddr + off) = data[i];
}

bus_dma_tag_t
bus_get_dma_tag(device_t dev)
{
	(void)dev;
	return (&fdh_dma_tag);
}

int
bus_dma_tag_create(bus_dma_tag_t parent, bus_size_t alignment,
    bus_addr_t boundary, bus_addr_t lowaddr, bus_addr_t highaddr,
    bus_dma_filter_t *filtfunc, void *filtfuncarg, bus_size_t maxsize,
    int nsegments, bus_size_t maxsegsz, int flags, bus_dma_lock_t *lockfunc,
    void *lockfuncarg, bus_dma_tag_t *dmat)
{
	(void)parent;
	(void)boundary;
	(void)lowaddr;
	(void)highaddr;
	(void)filtfunc;
	(void)filtfuncarg;
	(void)nsegments;
	(void)maxsegsz;
	(void)flags;
	(void)lockfunc;
	(void)lockfuncarg;
	fdh_dma_tag.alignment = alignment != 0 ? alignment : 1;
	fdh_dma_tag.maxsize = maxsize;
	*dmat = &fdh_dma_tag;
	return (0);
}

int
bus_dma_tag_destroy(bus_dma_tag_t dmat)
{
	(void)dmat;
	return (0);
}

int
bus_dmamem_alloc(bus_dma_tag_t dmat, void **vaddr, int flags,
    bus_dmamap_t *mapp)
{
	bus_size_t alignment, offset;

	(void)flags;
	alignment = dmat->alignment != 0 ? dmat->alignment : 4096;
	offset = (fdh_dma_used + alignment - 1) & ~(alignment - 1);
	if (offset + dmat->maxsize > fdh_dma_len)
		return (ENOMEM);
	fdh_dma_map.vaddr = (void *)(fdh_dma_vaddr + offset);
	fdh_dma_map.bus_addr = fdh_dma_bus + offset;
	fdh_dma_map.offset = offset;
	fdh_dma_map.len = dmat->maxsize;
	fdh_dma_used = offset + dmat->maxsize;
	memset(fdh_dma_map.vaddr, 0, dmat->maxsize);
	*vaddr = fdh_dma_map.vaddr;
	*mapp = &fdh_dma_map;
	return (0);
}

void
bus_dmamem_free(bus_dma_tag_t dmat, void *vaddr, bus_dmamap_t map)
{
	(void)dmat;
	(void)map;
	if ((uintptr_t)vaddr == fdh_dma_vaddr)
		fdh_dma_used = 0;
}

int
bus_dmamap_load(bus_dma_tag_t dmat, bus_dmamap_t map, void *buf,
    bus_size_t buflen, bus_dmamap_callback_t *callback, void *callback_arg,
    int flags)
{
	bus_dma_segment_t seg;
	uintptr_t offset;

	(void)dmat;
	(void)flags;
	offset = (uintptr_t)buf - fdh_dma_vaddr;
	if (offset >= fdh_dma_len || offset + buflen > fdh_dma_len)
		return (EFAULT);
	seg.ds_addr = fdh_dma_bus + offset;
	seg.ds_len = buflen;
	map->vaddr = buf;
	map->bus_addr = seg.ds_addr;
	map->offset = offset;
	map->len = buflen;
	callback(callback_arg, &seg, 1, 0);
	return (0);
}

void
bus_dmamap_unload(bus_dma_tag_t dmat, bus_dmamap_t dmamap)
{
	(void)dmat;
	(void)dmamap;
}

/* Map the FreeBSD pre/post operations to the single Raven sync direction (contract C22). */
static int
fdh_dma_sync_operation(int op)
{
	if ((op & (BUS_DMASYNC_PREREAD | BUS_DMASYNC_POSTWRITE)) != 0)
		return (FDH_DMA_SYNC_BIDIRECTIONAL);
	if ((op & BUS_DMASYNC_PREWRITE) != 0)
		return (FDH_DMA_SYNC_TO_DEVICE);
	if ((op & BUS_DMASYNC_POSTREAD) != 0)
		return (FDH_DMA_SYNC_FROM_DEVICE);
	return (0);
}

void
bus_dmamap_sync(bus_dma_tag_t dmat, bus_dmamap_t dmamap, int op)
{
	static int reported;
	int sync_op;

	(void)dmat;
	if (dmamap == NULL || fdh_dma_handle < 0 || dmamap->len == 0)
		return;
	sync_op = fdh_dma_sync_operation(op);
	if (sync_op == 0)
		return;
	if (fdh_host_dma_sync(fdh_dma_handle, dmamap->offset, dmamap->len,
	    (unsigned int)sync_op) < 0 && !reported) {
		reported = 1;
		fdh_printf("freebsd-host: dma sync op=%d failed\n", sync_op);
	}
}

/* ---------------------------------------------------------------------- */
/* PCI configuration                                                       */
/* ---------------------------------------------------------------------- */

static uint32_t
fdh_config_read(int reg, int width)
{
	uint32_t value = 0;

	if (fdh_config == NULL || reg < 0 || (bus_size_t)reg + width > fdh_config_len)
		return (0);
	switch (width) {
	case 1:
		value = fdh_config[reg];
		break;
	case 2:
		value = (uint32_t)fdh_config[reg] |
		    ((uint32_t)fdh_config[reg + 1] << 8);
		break;
	case 4:
		value = (uint32_t)fdh_config[reg] |
		    ((uint32_t)fdh_config[reg + 1] << 8) |
		    ((uint32_t)fdh_config[reg + 2] << 16) |
		    ((uint32_t)fdh_config[reg + 3] << 24);
		break;
	default:
		break;
	}
	return (value);
}

uint32_t
pci_read_config(device_t dev, int reg, int width)
{
	(void)dev;
	return (fdh_config_read(reg, width));
}

void
pci_write_config(device_t dev, int reg, uint32_t val, int width)
{
	int i;

	(void)dev;
	if (fdh_config == NULL || reg < 0 ||
	    (bus_size_t)reg + width > fdh_config_len)
		return;
	for (i = 0; i < width; i++)
		((volatile uint8_t *)fdh_config)[reg + i] =
		    (uint8_t)(val >> (8 * i));
}

uint16_t pci_get_vendor(device_t dev) { return ((uint16_t)pci_read_config(dev, 0x00, 2)); }
uint16_t pci_get_device(device_t dev) { return ((uint16_t)pci_read_config(dev, 0x02, 2)); }
uint16_t pci_get_subvendor(device_t dev) { return ((uint16_t)pci_read_config(dev, 0x2c, 2)); }
uint8_t pci_get_class(device_t dev) { return ((uint8_t)pci_read_config(dev, 0x0b, 1)); }
uint8_t pci_get_subclass(device_t dev) { return ((uint8_t)pci_read_config(dev, 0x0a, 1)); }

int
pci_alloc_msi(device_t dev, int *count)
{
	(void)dev;
	(void)count;
	return (ENXIO);
}

void
pci_release_msi(device_t dev)
{
	(void)dev;
}

int
pci_enable_busmaster(device_t dev)
{
	uint16_t command;

	command = (uint16_t)pci_read_config(dev, 0x04, 2);
	pci_write_config(dev, 0x04, (uint32_t)(command | 0x0004), 2);
	return (0);
}

/* ---------------------------------------------------------------------- */
/* sbuf                                                                    */
/* ---------------------------------------------------------------------- */

struct sbuf *
sbuf_new(struct sbuf *s, char *buf, int length, int flags)
{
	(void)buf;
	(void)flags;
	if (s == NULL)
		return (NULL);
	s->len = 0;
	s->size = (int)sizeof(s->buf);
	if (length > 0 && length < s->size)
		s->size = length;
	s->buf[0] = '\0';
	s->finished = 0;
	s->drain = NULL;
	s->drain_arg = NULL;
	return (s);
}

struct sbuf *
sbuf_new_for_sysctl(struct sbuf *s, char *buf, int length,
    struct sysctl_req *req)
{
	(void)req;
	return (sbuf_new(s, buf, length, 0));
}

void
sbuf_set_drain(struct sbuf *s, sbuf_drain_func *func, void *arg)
{
	s->drain = func;
	s->drain_arg = arg;
}

int
sbuf_printf_drain(void *arg, const char *data, int len)
{
	(void)arg;
	fwrite(data, 1, (size_t)len, stdout);
	return (len);
}

int
sbuf_vprintf(struct sbuf *s, const char *fmt, va_list ap)
{
	int written;

	if (s->len >= s->size - 1)
		return (0);
	written = vsnprintf(s->buf + s->len, (size_t)(s->size - s->len),
	    fmt, ap);
	if (written < 0)
		return (written);
	if (s->len + written >= s->size)
		s->len = s->size - 1;
	else
		s->len += written;
	return (written);
}

int
sbuf_printf(struct sbuf *s, const char *fmt, ...)
{
	va_list ap;
	int result;

	va_start(ap, fmt);
	result = sbuf_vprintf(s, fmt, ap);
	va_end(ap);
	return (result);
}

int
sbuf_putc(struct sbuf *s, int c)
{
	if (s->len < s->size - 1) {
		s->buf[s->len++] = (char)c;
		s->buf[s->len] = '\0';
	}
	return (c);
}

int
sbuf_finish(struct sbuf *s)
{
	if (s->drain != NULL && !s->finished)
		s->drain(s->drain_arg, s->buf, s->len);
	s->finished = 1;
	return (0);
}

void
sbuf_delete(struct sbuf *s)
{
	s->len = 0;
	s->finished = 0;
	s->drain = NULL;
}
