/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * NetBSD-shaped kernel API for the userland rump driver host.
 *
 * This header is first-party host glue.  It provides the types, macros and
 * prototypes an unmodified NetBSD driver compiled for this host calls.  The
 * NetBSD rump runtime (lib/librumpuser) is compiled unmodified and supplies
 * the host services behind these entry points; see addons/drivers/rump/NOTICE.
 */

#ifndef _RUMP_KPI_H_
#define _RUMP_KPI_H_

#include <sys/types.h>
#include <sys/time.h>

#include <errno.h>
#include <limits.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <arpa/inet.h>


#ifndef PRIuBUSSIZE
#define PRIuBUSSIZE "zu"
#endif
#ifndef PRIxBUSSIZE
#define PRIxBUSSIZE "zx"
#endif
#ifndef PRIxBUSADDR
#define PRIxBUSADDR "llx"
#endif
#ifndef PRIuBUSADDR
#define PRIuBUSADDR "llu"
#endif
#ifndef PRIxPADDR
#define PRIxPADDR "llx"
#endif

#ifndef LITTLE_ENDIAN
#define LITTLE_ENDIAN 1234
#endif
#ifndef BIG_ENDIAN
#define BIG_ENDIAN 4321
#endif
#ifndef BYTE_ORDER
#define BYTE_ORDER LITTLE_ENDIAN
#endif

static __inline uint16_t bswap16(uint16_t v) { return __builtin_bswap16(v); }
static __inline uint32_t bswap32(uint32_t v) { return __builtin_bswap32(v); }
static __inline uint64_t bswap64(uint64_t v) { return __builtin_bswap64(v); }

#ifndef __unused
#define __unused __attribute__((unused))
#endif
#ifndef __packed
#define __packed __attribute__((packed))
#endif
#ifndef __aligned
#define __aligned(n) __attribute__((aligned(n)))
#endif
#ifndef __used
#define __used __attribute__((used))
#endif
#ifndef __printflike
#define __printflike(fmt, arg) __attribute__((format(printf, fmt, arg)))
#endif
#ifndef __dead
#define __dead __attribute__((noreturn))
#endif
#ifndef __predict_true
#define __predict_true(x) __builtin_expect(!!(x), 1)
#endif
#ifndef __predict_false
#define __predict_false(x) __builtin_expect(!!(x), 0)
#endif
#define __diagused __unused
#define CTASSERT(expr) _Static_assert((expr), #expr)
#define EJUSTRETURN (-2)
#define __SHIFTIN(value, mask) ((value) * ((mask) & (-(mask))))
#define __SHIFTOUT(value, mask) (((value) & (mask)) / ((mask) & (-(mask))))

#ifndef MIN
#define MIN(a, b) ((a) < (b) ? (a) : (b))
#endif
#ifndef MAX
#define MAX(a, b) ((a) > (b) ? (a) : (b))
#endif
#ifndef howmany
#define howmany(x, y) (((x) + ((y) - 1)) / (y))
#endif
#ifndef roundup
#define roundup(x, y) ((((x) + ((y) - 1)) / (y)) * (y))
#endif

#ifndef __KERNEL_RCSID
#define __KERNEL_RCSID(id, string) struct __rcsid_hack_##id
#endif
#ifndef __BIT
#define __BIT(n) (1UL << (n))
#endif
#ifndef SET
#define SET(t, f) ((t) |= (f))
#endif
#ifndef CLR
#define CLR(t, f) ((t) &= ~(f))
#endif
#ifndef ISSET
#define ISSET(t, f) (((t) & (f)) != 0)
#endif
#ifndef __BITS
#define __BITS(m, n) ( \
	((m) >= (n)) ? \
	((~0UL << (n)) & (~0UL >> (sizeof(unsigned long) * 8 - 1 - (m)))) : \
	((~0UL << (m)) & (~0UL >> (sizeof(unsigned long) * 8 - 1 - (n)))))
#endif
#ifndef __CONCAT
#define __CONCAT1(x, y) x##y
#define __CONCAT(x, y) __CONCAT1(x, y)
#endif
#define ___STRING(x) __STRING(x)
#define __STRING(x) #x

/* ---------------------------------------------------------------------- */
/* autoconf(9)                                                             */
/* ---------------------------------------------------------------------- */

typedef struct device *device_t;
typedef struct cfdata *cfdata_t;
typedef struct cfdriver *cfdriver_t;
typedef struct cfattach *cfattach_t;
typedef struct pmf_qual pmf_qual_t;

typedef enum devclass {
	DV_DULL,
	DV_CPU,
	DV_DISK,
	DV_IFNET,
	DV_TAPE,
	DV_TTY,
	DV_AUDIODEV,
	DV_DISPLAYDEV,
	DV_BUS,
	DV_VIRTUAL,
} devclass_t;

typedef enum devact {
	DVACT_DEACTIVATE
} devact_t;

struct cfparent {
	const char *cfp_iattr;
	const char *cfp_parent;
	int cfp_unit;
};

struct cfdata {
	const char *cf_name;
	const char *cf_atname;
	unsigned int cf_unit : 24;
	unsigned char cf_fstate;
	int *cf_loc;
	int cf_flags;
	const struct cfparent *cf_pspec;
};

#define FSTATE_NOTFOUND 0
#define FSTATE_FOUND 1
#define FSTATE_STAR 2
#define FSTATE_DSTAR 3
#define FSTATE_DNOTFOUND 4

struct cfattach {
	const char *ca_name;
	size_t ca_devsize;
	int ca_flags;
	int (*ca_match)(device_t, cfdata_t, void *);
	void (*ca_attach)(device_t, device_t, void *);
	int (*ca_detach)(device_t, int);
	int (*ca_activate)(device_t, devact_t);
	int (*ca_rescan)(device_t, const char *, const int *);
	void (*ca_childdetached)(device_t, device_t);
};

struct cfiattrdata;

struct cfdriver {
	device_t *cd_devs;
	const char *cd_name;
	devclass_t cd_class;
	int cd_ndevs;
	const struct cfiattrdata *const *cd_attrs;
};

struct cfattachinit {
	const char *cfai_name;
	struct cfattach *const *cfai_list;
	void *const *cfai_iattrs;
};

#define DVF_PRIV_ALLOC 0x0002

#define CFATTACH_DECL3_NEW(name, ddsize, matfn, attfn, detfn, actfn, \
	rescanfn, chdetfn, __flags) \
	struct cfattach __CONCAT(name, _ca) = { \
		.ca_name = ___STRING(name), \
		.ca_devsize = (ddsize), \
		.ca_flags = (__flags) | DVF_PRIV_ALLOC, \
		.ca_match = (matfn), \
		.ca_attach = (attfn), \
		.ca_detach = (detfn), \
		.ca_activate = (actfn), \
		.ca_rescan = (rescanfn), \
		.ca_childdetached = (chdetfn), \
	}

#define CFATTACH_DECL2_NEW(name, ddsize, matfn, attfn, detfn, actfn, \
	rescanfn, chdetfn) \
	CFATTACH_DECL3_NEW(name, ddsize, matfn, attfn, detfn, actfn, \
	    rescanfn, chdetfn, 0)

#define CFATTACH_DECL_NEW(name, ddsize, matfn, attfn, detfn, actfn) \
	CFATTACH_DECL2_NEW(name, ddsize, matfn, attfn, detfn, actfn, NULL, NULL)

#define CFDRIVER_DECL(name, class, attrs) \
	struct cfdriver __CONCAT(name, _cd) = { \
		.cd_name = ___STRING(name), \
		.cd_class = (class), \
		.cd_attrs = (attrs), \
	}

struct device {
	cfdata_t dv_cfdata;
	cfdriver_t dv_cfdriver;
	cfattach_t dv_cfattach;
	int dv_unit;
	char dv_xname[16];
	device_t dv_parent;
	void *dv_private;
	int dv_flags;
	devclass_t dv_class;
	device_t dv_child;
	device_t dv_sibling;
	bool dv_inactive;
	bool (*dv_suspend)(device_t, const pmf_qual_t *);
	bool (*dv_resume)(device_t, const pmf_qual_t *);
	struct rump_properties *dv_properties;
	uint8_t dv_mac[6];
	bool dv_has_mac;
};

typedef int (*cfprint_t)(void *, const char *);
#define QUIET 0
#define UNCONF 1
#define UNSUPP 2

#define DEVICE_XNAME_SIZE 16
#define DVUNIT_ANY (-1)
#define DETACH_FORCE 0x01
#define DETACH_QUIET 0x02

int config_match(device_t, cfdata_t, void *);
int config_probe(device_t, cfdata_t, void *);
cfdata_t config_search(device_t, void *, cfprint_t);
struct cfargs {
	int (*submatch)(device_t, cfdata_t, const int *, void *);
	const char *iattr;
	const int *locators;
};
#define CFARGS(...) (&(const struct cfargs){__VA_ARGS__})
int config_stdsubmatch(device_t, cfdata_t, const int *, void *);
device_t config_found(device_t, void *, cfprint_t, const struct cfargs *);
device_t config_attach(device_t, cfdata_t, void *, cfprint_t);
device_t config_rootfound(const char *, void *);
int config_detach(device_t, int);
void device_register(device_t, void *);

void config_init(struct cfdata *);
void config_register_cfattach(const char *name, struct cfattach *ca);
int config_finalize_register(device_t, int (*)(device_t));
int config_detach_children(device_t, int);

/* ---------------------------------------------------------------------- */
/* device accessors                                                        */
/* ---------------------------------------------------------------------- */

static __inline const char *
device_xname(device_t dev)
{
	return dev->dv_xname;
}

static __inline int
device_unit(device_t dev)
{
	return dev->dv_unit;
}

static __inline device_t
device_parent(device_t dev)
{
	return dev->dv_parent;
}

static __inline cfdata_t
device_cfdata(device_t dev)
{
	return dev->dv_cfdata;
}

static __inline devclass_t
device_class(device_t dev)
{
	return dev->dv_class;
}

static __inline void *
device_get_softc(device_t dev)
{
	return dev->dv_private;
}

static __inline void *
device_private(device_t dev)
{
	return dev == NULL ? NULL : dev->dv_private;
}

static __inline void
device_set_softc(device_t dev, void *softc)
{
	dev->dv_private = softc;
}

int device_is_a(device_t, const char *);
bool device_is_active(device_t);
bool pmf_device_register(device_t, bool (*)(device_t, const pmf_qual_t *),
    bool (*)(device_t, const pmf_qual_t *));
void device_printf(device_t, const char *, ...) __printflike(2, 3);
void aprint_normal(const char *, ...) __printflike(1, 2);
void aprint_verbose(const char *, ...) __printflike(1, 2);
void aprint_error(const char *, ...) __printflike(1, 2);
void aprint_debug(const char *, ...) __printflike(1, 2);
void aprint_naive(const char *, ...) __printflike(1, 2);
#define aprint_normal_dev(dev, fmt, ...) \
	aprint_normal("%s: " fmt, device_xname(dev), ##__VA_ARGS__)
#define aprint_verbose_dev(dev, fmt, ...) \
	aprint_verbose("%s: " fmt, device_xname(dev), ##__VA_ARGS__)
#define aprint_error_dev(dev, fmt, ...) \
	aprint_error("%s: " fmt, device_xname(dev), ##__VA_ARGS__)
#define aprint_debug_dev(dev, fmt, ...) \
	aprint_debug("%s: " fmt, device_xname(dev), ##__VA_ARGS__)

void panic(const char *, ...) __dead __printflike(1, 2);
#define KASSERT(cond) do { \
	if (__predict_false(!(cond))) \
		panic("%s:%d: assertion failed: %s", __FILE__, __LINE__, #cond); \
} while (0)
#define KASSERTMSG(cond, fmt, ...) do { \
	if (__predict_false(!(cond))) \
		panic("%s:%d: " fmt, __FILE__, __LINE__, ##__VA_ARGS__); \
} while (0)

/* ---------------------------------------------------------------------- */
/* memory, time and locks                                                  */
/* ---------------------------------------------------------------------- */

#define KM_SLEEP 0x0000
#define KM_NOSLEEP 0x0001
#define KM_ZERO 0x0002

void *kmem_alloc(size_t, int);
void *kmem_zalloc(size_t, int);
void kmem_free(void *, size_t);

void delay(unsigned int);
#define DELAY(n) delay(n)

typedef struct kmutex {
	void *mtx_obj;
} kmutex_t;

typedef struct kcondvar {
	void *cv_obj;
} kcondvar_t;

void mutex_init(kmutex_t *, int, int);
void mutex_destroy(kmutex_t *);
void mutex_enter(kmutex_t *);
void mutex_exit(kmutex_t *);
bool mutex_owned(kmutex_t *);
int mutex_tryenter(kmutex_t *);
kmutex_t *mutex_obj_alloc(int, int);
void mutex_obj_free(kmutex_t *);
#define MUTEX_DEFAULT 0
#define MUTEX_SPIN 1

void cv_init(kcondvar_t *, const char *);
void cv_destroy(kcondvar_t *);
void cv_wait(kcondvar_t *, kmutex_t *);
int cv_timedwait(kcondvar_t *, kmutex_t *, int);
void cv_signal(kcondvar_t *);
void cv_broadcast(kcondvar_t *);

void getmicrouptime(struct timeval *);
int tsleep(void *, int, const char *, int);
void wakeup(void *);

/* ---------------------------------------------------------------------- */
/* bus_space(9)                                                            */
/* ---------------------------------------------------------------------- */

typedef uint64_t bus_addr_t;
typedef size_t bus_size_t;
#define BUS_ADDR_LO32(addr) ((uint32_t)(addr))
#define BUS_ADDR_HI32(addr) ((uint32_t)((uint64_t)(addr) >> 32))

struct bus_space_tag;
typedef struct bus_space_tag *bus_space_tag_t;
typedef uintptr_t bus_space_handle_t;

#define BUS_SPACE_MAP_CACHEABLE 0x01
#define BUS_SPACE_MAP_LINEAR 0x02
#define BUS_SPACE_MAP_PREFETCHABLE 0x04
#define BUS_SPACE_BARRIER_READ 0x01
#define BUS_SPACE_BARRIER_WRITE 0x02

int bus_space_map(bus_space_tag_t, bus_addr_t, bus_size_t, int,
    bus_space_handle_t *);
void bus_space_unmap(bus_space_tag_t, bus_space_handle_t, bus_size_t);
int bus_space_subregion(bus_space_tag_t, bus_space_handle_t, bus_size_t,
    bus_size_t, bus_space_handle_t *);
void bus_space_barrier(bus_space_tag_t, bus_space_handle_t, bus_size_t,
    bus_size_t, int);

uint8_t bus_space_read_1(bus_space_tag_t, bus_space_handle_t, bus_size_t);
uint16_t bus_space_read_2(bus_space_tag_t, bus_space_handle_t, bus_size_t);
uint32_t bus_space_read_4(bus_space_tag_t, bus_space_handle_t, bus_size_t);
uint64_t bus_space_read_8(bus_space_tag_t, bus_space_handle_t, bus_size_t);
void bus_space_write_1(bus_space_tag_t, bus_space_handle_t, bus_size_t,
    uint8_t);
void bus_space_write_2(bus_space_tag_t, bus_space_handle_t, bus_size_t,
    uint16_t);
void bus_space_write_4(bus_space_tag_t, bus_space_handle_t, bus_size_t,
    uint32_t);
void bus_space_write_8(bus_space_tag_t, bus_space_handle_t, bus_size_t,
    uint64_t);

#define bus_space_read_stream_1 bus_space_read_1
#define bus_space_read_stream_2 bus_space_read_2
#define bus_space_read_stream_4 bus_space_read_4
#define bus_space_read_stream_8 bus_space_read_8
#define bus_space_write_stream_1 bus_space_write_1
#define bus_space_write_stream_2 bus_space_write_2
#define bus_space_write_stream_4 bus_space_write_4
#define bus_space_write_stream_8 bus_space_write_8

/* ---------------------------------------------------------------------- */
/* PCI                                                                     */
/* ---------------------------------------------------------------------- */

#include <dev/pci/pcireg.h>

typedef uint32_t pcireg_t;
typedef uint64_t pcitag_t;
typedef struct pci_chipset *pci_chipset_tag_t;
typedef void *pci_intr_handle_t;

struct pci_chipset {
	int pc_id;
};

struct pci_attach_args {
	bus_space_tag_t pa_iot;
	bus_space_tag_t pa_memt;
	void *pa_dmat;
	void *pa_dmat64;
	pci_chipset_tag_t pa_pc;
	int pa_flags;
	unsigned int pa_bus;
	unsigned int pa_device;
	unsigned int pa_function;
	pcitag_t pa_tag;
	pcireg_t pa_id;
	pcireg_t pa_class;
	unsigned int pa_intrswiz;
	pcitag_t pa_intrtag;
	pci_intr_pin_t pa_intrpin;
	pci_intr_line_t pa_intrline;
	pci_intr_pin_t pa_rawintrpin;
};

struct pcibus_attach_args {
	bus_space_tag_t pba_iot;
	bus_space_tag_t pba_memt;
	void *pba_dmat;
	void *pba_dmat64;
	pci_chipset_tag_t pba_pc;
	int pba_flags;
	int pba_bus;
	int pba_sub;
	pcitag_t *pba_bridgetag;
	unsigned int pba_intrswiz;
	pcitag_t pba_intrtag;
};

#define PCI_FLAGS_IO_OKAY 0x01
#define PCI_FLAGS_MEM_OKAY 0x02
#define PCI_FLAGS_MSI_OKAY 0x20

#define PCI_CONF_LOCK 0
#define PCI_CONF_UNLOCK 1

pcitag_t pci_make_tag(pci_chipset_tag_t, int, int, int);
void pci_decompose_tag(pci_chipset_tag_t, pcitag_t, int *, int *, int *);
pcireg_t pci_conf_read(pci_chipset_tag_t, pcitag_t, int);
void pci_conf_write(pci_chipset_tag_t, pcitag_t, int, pcireg_t);

int pci_mapreg_map(const struct pci_attach_args *, int, pcireg_t, int,
    bus_space_tag_t *, bus_space_handle_t *, bus_addr_t *, bus_size_t *);
int pci_mapreg_info(pci_chipset_tag_t, pcitag_t, int, pcireg_t,
    bus_addr_t *, bus_size_t *, int *);
pcireg_t pci_mapreg_type(pci_chipset_tag_t, pcitag_t, int);

int pci_intr_map(const struct pci_attach_args *, pci_intr_handle_t *);
void *pci_intr_establish_xname(pci_chipset_tag_t, pci_intr_handle_t, int,
    int (*)(void *), void *, const char *);
void pci_intr_disestablish(pci_chipset_tag_t, void *);
const char *pci_intr_string(pci_chipset_tag_t, pci_intr_handle_t, char *,
    size_t);

#define IPL_NONE 0
#define IPL_SOFTCLOCK 1
#define IPL_SOFTBIO 2
#define IPL_SOFTNET 3
#define IPL_SOFTSERIAL 4
#define IPL_VM 5
#define IPL_SCHED 6
#define IPL_HIGH 7
#define IPL_NET IPL_SOFTNET
#define IPL_TTY IPL_SOFTSERIAL
#define IPL_BIO IPL_SOFTBIO
#define IPL_CLOCK IPL_SOFTCLOCK
#define IPL_SERIAL IPL_SOFTSERIAL

/* ---------------------------------------------------------------------- */
/* Raven host back end                                                     */
/* ---------------------------------------------------------------------- */

struct rump_host_bar {
	void *base;
	bus_size_t size;
};

int rump_host_runtime_init(void);
void *rump_host_map(int handle, bus_size_t length, int write);
void rump_host_write(const char *buf, size_t length);
void rump_host_vprintf(const char *format, va_list ap);
void rump_host_printf(const char *format, ...) __printflike(1, 2);
extern bool rump_host_trace;
int rump_host_attach_backend(const char *name, const char *bus,
    unsigned int device, unsigned int function, unsigned int irq_line,
    struct rump_host_bar *bar, void *config, bus_size_t config_size);
void rump_host_set_bar(int index);
int rump_host_bar_index(void);
volatile uint8_t *rump_host_config_base(void);
bus_size_t rump_host_config_size(void);
void rump_host_set_irq_handle(int handle);
int rump_host_intr_wait(int timeout_ns);
int rump_host_intr_establish(int (*)(void *), void *);
int rump_host_interrupts(void);
const char *rump_host_device_name(void);

/* DMA window and the host services the bus_dma and mbuf glue use. */
void rump_host_dma_configure(int handle, void *va, bus_size_t size,
    uint64_t bus);
int rump_host_dma_ready(void);
int rump_host_dma_sync(int handle, uint64_t offset, uint64_t len, int op);
int rump_dma_in_window(const void *pointer, bus_size_t length, uint64_t *bus);
void *rump_dma_cluster_alloc(void);
int rump_dma_reserve_tx(unsigned int);
void *rump_dma_tx_cluster_alloc(void);
void rump_dma_cluster_free(void *pointer);
int rump_bus_dma_selftest(void *tag);

/* Received-frame capture the qtest asserts after the driver delivers it. */
struct rump_capture {
	int valid;
	uint16_t ether_type;
	int arp_opcode;
	uint8_t source[6];
	uint32_t sender;
	uint32_t target;
	size_t length;
};

void rump_host_capture_clear(void);
int rump_host_capture_ready(void);
const struct rump_capture *rump_host_capture(void);
extern struct ifnet *rump_host_ifnet;
int rump_vioif_prove(void);

#endif /* _RUMP_KPI_H_ */
