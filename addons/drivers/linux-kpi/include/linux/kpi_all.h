// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Minimal Linux kernel API surface for the in-process Linux KPI host. This is a
// purpose-built shim for the unmodified Intel e1000 driver, not a general
// kernel. The API shapes and error conventions follow the Linux KPI contract;
// the implementation lives in src/kpi.c and maps it to Raven's MMIO, DMA and
// IRQ handles.

#ifndef RAVEN_LINUX_KPI_ALL_H
#define RAVEN_LINUX_KPI_ALL_H

#include <errno.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* ---------------------------------------------------------------------- */
/* Base types and compiler helpers                                        */
/* ---------------------------------------------------------------------- */

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int8_t s8;
typedef int16_t s16;
typedef int32_t s32;
typedef int64_t s64;
typedef uint16_t __le16;
typedef uint32_t __le32;
typedef uint64_t __le64;
typedef uint16_t __be16;
typedef uint32_t __be32;
typedef uint64_t __be64;
typedef unsigned long dma_addr_t;
typedef unsigned int gfp_t;
typedef unsigned long irq_flags_t;
typedef int irqreturn_t;
typedef unsigned long long netdev_features_t;

struct net_device;
struct sk_buff;
struct napi_struct;
struct ethtool_ops;
struct ethtool_ts_info;
struct pci_dev;
enum ethtool_phys_id_state;
struct page;
struct ifreq;
struct iphdr;
struct ipv6hdr;
struct tcphdr;
struct udphdr;

#define __iomem
#define __user
#define __force
#define __bitwise
#define __read_mostly
#ifndef __maybe_unused
#define __maybe_unused __attribute__((unused))
#endif
#define __always_unused __attribute__((unused))
#define __init
#define __exit
#define __devinit
#define __devexit
#define noinline __attribute__((noinline))
#define might_sleep() do { } while (0)
#define barrier() __asm__ __volatile__("" ::: "memory")
#define smp_mb() barrier()
#define smp_rmb() barrier()
#define smp_wmb() barrier()
#define smp_mb__before_atomic() barrier()
#define smp_mb__after_atomic() barrier()
#define smp_store_release(p, v) do { barrier(); *(p) = (v); barrier(); } while (0)
#define smp_load_acquire(p) ({ barrier(); __typeof__(*(p)) __v = *(p); barrier(); __v; })
#define READ_ONCE(x) (*(volatile __typeof__(x) *)&(x))
#define WRITE_ONCE(x, v) do { *(volatile __typeof__(x) *)&(x) = (v); } while (0)
#define ACCESS_ONCE(x) READ_ONCE(x)
#define likely(x) __builtin_expect(!!(x), 1)
#define unlikely(x) __builtin_expect(!!(x), 0)

#define ARRAY_SIZE(a) (sizeof(a) / sizeof((a)[0]))
#define ALIGN(x, a) (((x) + ((a) - 1)) & ~((a) - 1))
#define IS_ALIGNED(x, a) (((x) & ((a) - 1)) == 0)
#define DIV_ROUND_UP(n, d) (((n) + (d) - 1) / (d))
#define BIT(n) (1UL << (n))
#define BITS_TO_LONGS(n) (((n) + 63) / 64)
#define container_of(ptr, type, member) \
	((type *)((char *)(ptr) - __builtin_offsetof(type, member)))
#define FIELD_GET(mask, value) (((value) & (mask)) >> __builtin_ctzl(mask))
#define min(a, b) ((a) < (b) ? (a) : (b))
#define max(a, b) ((a) > (b) ? (a) : (b))
#define clamp(v, lo, hi) min(max(v, lo), hi)
#define swap(a, b) do { __typeof__(a) t = (a); (a) = (b); (b) = t; } while (0)
#define do_div(n, base) ((n) % (base))
#define __MODULE_STRING(x) #x

#define ETH_ALEN 6
#define ETH_ZLEN 60
#define ETH_FCS_LEN 4
#define ETH_HLEN 14
#define ETH_DATA_LEN 1500
#define ETH_FRAME_LEN 1514
#define ETH_P_8021Q 0x8100
#define ETH_P_IP 0x0800
#define ETH_P_IPV6 0x86DD
#define ETH_P_ARP 0x0806
#define VLAN_N_VID 4096
#define VLAN_HLEN 4
#define VLAN_ETH_HLEN 18
#define MAXIMUM_ETHERNET_VLAN_SIZE 1522
#define NET_IP_ALIGN 2
#define SMP_CACHE_BYTES 64
#define SKB_DATA_ALIGN(X) ALIGN(X, SMP_CACHE_BYTES)
#define MAX_ADDR_LEN 20
#define MAX_SKB_FRAGS 17

struct list_head {
	struct list_head *next;
	struct list_head *prev;
};

struct sockaddr {
	unsigned short sa_family;
	char sa_data[14];
};

struct netdev_hw_addr {
	struct list_head addr_list;
	unsigned char addr[MAX_ADDR_LEN];
};
#define IPPROTO_TCP 6
#define IPPROTO_UDP 17
#define IPPROTO_IPV6 41
#define IRQ_NONE 0
#define IRQ_HANDLED 1
#define IRQ_WAKE_THREAD 2

/* ---------------------------------------------------------------------- */
/* errno values (Linux numbers; the host uses the same values)             */
/* ---------------------------------------------------------------------- */
#ifndef EOPNOTSUPP
#define EOPNOTSUPP 95
#endif
#ifndef ENODEV
#define ENODEV 19
#endif
#ifndef ENOMEM
#define ENOMEM 12
#endif
#ifndef EIO
#define EIO 5
#endif
#ifndef EAGAIN
#define EAGAIN 11
#endif
#ifndef EBUSY
#define EBUSY 16
#endif
#ifndef EINVAL
#define EINVAL 22
#endif
#ifndef ENOSPC
#define ENOSPC 28
#endif
#ifndef EPERM
#define EPERM 1
#endif
#ifndef ENXIO
#define ENXIO 6
#endif
#ifndef ENOSYS
#define ENOSYS 38
#endif
#ifndef ENOENT
#define ENOENT 2
#endif
#ifndef EEXIST
#define EEXIST 17
#endif
#ifndef EFAULT
#define EFAULT 14
#endif
#ifndef ENOTSUP
#define ENOTSUP EOPNOTSUPP
#endif
#ifndef EADDRNOTAVAIL
#define EADDRNOTAVAIL 99
#endif

/* ---------------------------------------------------------------------- */
/* Lists, atomics and locks (single-threaded host)                         */
/* ---------------------------------------------------------------------- */

#define LIST_HEAD_INIT(name) { &(name), &(name) }
#define LIST_HEAD(name) struct list_head name = LIST_HEAD_INIT(name)

static inline void INIT_LIST_HEAD(struct list_head *list)
{
	list->next = list;
	list->prev = list;
}

static inline void __list_add(struct list_head *new_entry,
			      struct list_head *prev,
			      struct list_head *next)
{
	next->prev = new_entry;
	new_entry->next = next;
	new_entry->prev = prev;
	prev->next = new_entry;
}

static inline void list_add(struct list_head *new_entry, struct list_head *head)
{
	__list_add(new_entry, head, head->next);
}

static inline void list_add_tail(struct list_head *new_entry,
				 struct list_head *head)
{
	__list_add(new_entry, head->prev, head);
}

static inline void list_del(struct list_head *entry)
{
	entry->prev->next = entry->next;
	entry->next->prev = entry->prev;
	entry->next = entry->prev = NULL;
}

static inline int list_empty(const struct list_head *head)
{
	return head->next == head;
}

#define list_entry(ptr, type, member) container_of(ptr, type, member)
#define list_first_entry(ptr, type, member) \
	list_entry((ptr)->next, type, member)
#define list_for_each_entry(pos, head, member) \
	for (pos = list_first_entry(head, __typeof__(*pos), member); \
	     &pos->member != (head); \
	     pos = list_entry(pos->member.next, __typeof__(*pos), member))

struct atomic_t {
	int counter;
};

typedef struct atomic_t atomic_t;

static inline int atomic_read(const atomic_t *v)
{
	return READ_ONCE(v->counter);
}

static inline void atomic_set(atomic_t *v, int value)
{
	WRITE_ONCE(v->counter, value);
}

static inline void atomic_inc(atomic_t *v)
{
	v->counter++;
}

static inline void atomic_dec(atomic_t *v)
{
	v->counter--;
}

typedef struct {
	int locked;
} spinlock_t;

#define DEFINE_SPINLOCK(name) spinlock_t name = { 0 }
#define spin_lock_init(lock) do { (lock)->locked = 0; } while (0)
#define spin_lock(lock) do { (void)(lock); } while (0)
#define spin_unlock(lock) do { (void)(lock); } while (0)
#define spin_lock_irq(lock) do { (void)(lock); } while (0)
#define spin_unlock_irq(lock) do { (void)(lock); } while (0)
#define spin_lock_irqsave(lock, flags) \
	do { (void)(lock); (flags) = 0; } while (0)
#define spin_unlock_irqrestore(lock, flags) \
	do { (void)(lock); (void)(flags); } while (0)
#define spin_lock_bh(lock) spin_lock(lock)
#define spin_unlock_bh(lock) spin_unlock(lock)

typedef struct {
	int locked;
} mutex_t;

struct mutex {
	int locked;
};

#define DEFINE_MUTEX(name) struct mutex name = { 0 }
#define mutex_init(m) do { (m)->locked = 0; } while (0)
static inline void mutex_lock(struct mutex *m)
{
	m->locked = 1;
}

static inline void mutex_unlock(struct mutex *m)
{
	m->locked = 0;
}

static inline int mutex_is_locked(struct mutex *m)
{
	return m->locked;
}

/* ---------------------------------------------------------------------- */
/* Bit operations                                                          */
/* ---------------------------------------------------------------------- */

static inline void set_bit(unsigned long nr, volatile unsigned long *addr)
{
	addr[nr / 64] |= 1UL << (nr % 64);
}

static inline void clear_bit(unsigned long nr, volatile unsigned long *addr)
{
	addr[nr / 64] &= ~(1UL << (nr % 64));
}

static inline int test_bit(unsigned long nr, const volatile unsigned long *addr)
{
	return (addr[nr / 64] >> (nr % 64)) & 1UL;
}

static inline int test_and_set_bit(unsigned long nr, volatile unsigned long *addr)
{
	int old = test_bit(nr, addr);
	set_bit(nr, addr);
	return old;
}

static inline int test_and_clear_bit(unsigned long nr, volatile unsigned long *addr)
{
	int old = test_bit(nr, addr);
	clear_bit(nr, addr);
	return old;
}

#define fls(word) ({ unsigned int __w = (word); \
	__w ? 32 - __builtin_clz(__w) : 0; })

#define ffs(word) __builtin_ffs(word)

#define for_each_set_bit(bit, addr, size) \
	for ((bit) = 0; (bit) < (size); (bit)++)

/* ---------------------------------------------------------------------- */
/* Time, delay and work queues                                             */
/* ---------------------------------------------------------------------- */

#define HZ 1000
extern unsigned long jiffies;

static inline unsigned long msecs_to_jiffies(unsigned int msec)
{
	return (unsigned long)msec;
}

static inline unsigned int jiffies_to_msecs(unsigned long j)
{
	return (unsigned int)j;
}

#define time_after(a, b) ((long)((b) - (a)) < 0)
#define time_before(a, b) time_after(b, a)
#define time_after_eq(a, b) ((long)((a) - (b)) >= 0)
#define time_before_eq(a, b) time_after_eq(b, a)

void udelay(unsigned long usecs);
void mdelay(unsigned long msecs);
void msleep(unsigned int msecs);
int msleep_interruptible(unsigned int msecs);
void usleep_range(unsigned long min, unsigned long max);
void cond_resched(void);

struct timer_list {
	void (*function)(struct timer_list *);
	unsigned long expires;
};

struct work_struct {
	void (*func)(struct work_struct *);
	struct list_head entry;
	int pending;
};

struct delayed_work {
	struct work_struct work;
	unsigned long expires;
};

#define INIT_WORK(work, fn) \
	do { (work)->func = (fn); (work)->pending = 0; \
	     INIT_LIST_HEAD(&(work)->entry); } while (0)
#define INIT_DELAYED_WORK(dw, fn) \
	do { INIT_WORK(&(dw)->work, fn); (dw)->expires = 0; } while (0)
#define schedule_work(work) kpi_schedule_work(work)
#define schedule_delayed_work(work, delay) \
	kpi_schedule_delayed_work((work), (delay))
#define cancel_work_sync(work) kpi_cancel_work((work))
#define cancel_delayed_work_sync(dw) kpi_cancel_work(&(dw)->work)

int kpi_schedule_work(struct work_struct *work);
int kpi_schedule_delayed_work(struct delayed_work *work, unsigned long delay);
int kpi_cancel_work(struct work_struct *work);

/* ---------------------------------------------------------------------- */
/* Allocation                                                              */
/* ---------------------------------------------------------------------- */

void *kmalloc(size_t size, gfp_t flags);
void *kzalloc(size_t size, gfp_t flags);
void *kcalloc(size_t n, size_t size, gfp_t flags);
void *kmalloc_array(size_t n, size_t size, gfp_t flags);
void *vzalloc(size_t size);
void *vmalloc(size_t size);
void vfree(const void *ptr);
void kfree(const void *ptr);

#define GFP_KERNEL 0
#define GFP_ATOMIC 1
#define GFP_DMA 2
#define __GFP_ZERO 4

/* ---------------------------------------------------------------------- */
/* Byte order                                                              */
/* ---------------------------------------------------------------------- */

#define cpu_to_le16(value) ((u16)(value))
#define cpu_to_le32(value) ((u32)(value))
#define cpu_to_le64(value) ((u64)(value))
#define le16_to_cpu(value) ((u16)(value))
#define le32_to_cpu(value) ((u32)(value))
#define le64_to_cpu(value) ((u64)(value))
#define cpu_to_be16(value) ((u16)((((u16)(value) & 0xff) << 8) | \
				  (((u16)(value) >> 8) & 0xff)))
#define cpu_to_be32(value) ((u32)((((u32)(value) & 0xff) << 24) | \
				  (((u32)(value) & 0xff00) << 8) | \
				  (((u32)(value) >> 8) & 0xff00) | \
				  (((u32)(value) >> 24) & 0xff)))
#define be16_to_cpu(value) cpu_to_be16(value)
#define be32_to_cpu(value) cpu_to_be32(value)
#define htons(value) cpu_to_be16(value)
#define ntohs(value) be16_to_cpu(value)
#define htonl(value) cpu_to_be32(value)
#define cpu_to_le16s(value) do { (void)(value); } while (0)
#define le16_to_cpus(value) do { (void)(value); } while (0)

/* ---------------------------------------------------------------------- */
/* MMIO                                                                    */
/* ---------------------------------------------------------------------- */

static inline u8 readb(const volatile void *addr)
{
	return *(const volatile u8 *)addr;
}

static inline u16 readw(const volatile void *addr)
{
	return *(const volatile u16 *)addr;
}

static inline u32 readl(const volatile void *addr)
{
	return *(const volatile u32 *)addr;
}

static inline void writeb(u8 value, volatile void *addr)
{
	*(volatile u8 *)addr = value;
}

static inline void writew(u16 value, volatile void *addr)
{
	*(volatile u16 *)addr = value;
}

static inline void writel(u32 value, volatile void *addr)
{
	*(volatile u32 *)addr = value;
}

static inline void outl(u32 value, u32 port)
{
	(void)value;
	(void)port;
}

static inline void iowrite16_rep(volatile void *addr, const void *data, unsigned int count)
{
	const u16 *src = data;
	volatile u16 *dst = addr;
	while (count--)
		*dst++ = *src++;
}

static inline void ioread16_rep(volatile void *addr, void *data, unsigned int count)
{
	u16 *dst = data;
	volatile u16 *src = addr;
	while (count--)
		*dst++ = *src++;
}

void *ioremap(unsigned long phys, unsigned long size);
void iounmap(void *addr);
void *pci_ioremap_bar(struct pci_dev *pdev, int bar);
void *phys_to_virt(unsigned long phys);
unsigned long virt_to_phys(const void *addr);

/* ---------------------------------------------------------------------- */
/* PCI                                                                     */
/* ---------------------------------------------------------------------- */

#define PCI_VENDOR_ID_INTEL 0x8086
#define PCI_ANY_ID 0xFFFF
#define PCI_DEVICE(vend, dev) \
	.vendor = (vend), .device = (dev), \
	.subvendor = PCI_ANY_ID, .subdevice = PCI_ANY_ID
#define PCI_DEVICE_ID_INTEL_E1000 0x100E
#define IORESOURCE_MEM 0x00000200
#define IORESOURCE_IO 0x00000100
#define PCI_COMMAND 0x04
#define PCI_COMMAND_MEMORY 0x0002
#define PCI_COMMAND_MASTER 0x0004
#define PCI_D0 0
#define PCI_D3hot 3
#define PCI_D3cold 4
enum system_state {
	SYSTEM_BOOTING = 0,
	SYSTEM_RUNNING,
	SYSTEM_HALT,
	SYSTEM_POWER_OFF,
	SYSTEM_RESTART,
	SYSTEM_SUSPEND,
};
extern enum system_state system_state;
#define PMSG_SUSPEND 3
#define PMSG_RESUME 4
#define PCI_ERS_RESULT_CAN_RECOVER 1
#define PCI_ERS_RESULT_RECOVERED 2
#define PCI_ERS_RESULT_NEED_RESET 3
#define PCI_ERS_RESULT_DISCONNECT 4
#define PCI_ERS_RESULT_NONE 5
typedef int pci_ers_result_t;
typedef int pci_channel_state_t;
#define pci_channel_io_normal 0
#define pci_channel_io_frozen 1
#define pci_channel_io_perm_failure 2
#define PCI_SLOT(devfn) (((devfn) >> 3) & 0x1f)
#define PCI_FUNC(devfn) ((devfn) & 0x07)
#define PCI_STD_NUM_BARS 6
#define DUMP_PREFIX_OFFSET 0
#define DUMP_PREFIX_ADDRESS 1
#define DUMP_PREFIX_NONE 2

struct device {
	void *parent;
};

struct device_driver {
	const char *name;
	const void *pm;
};

struct pci_device_id {
	uint32_t vendor;
	uint32_t device;
	uint32_t subvendor;
	uint32_t subdevice;
	uint32_t class;
	uint32_t class_mask;
	unsigned long driver_data;
};

struct pci_dev {
	struct device dev;
	uint16_t vendor;
	uint16_t device;
	uint16_t subsystem_vendor;
	uint16_t subsystem_device;
	uint8_t revision;
	unsigned int irq;
	unsigned int devfn;
	void *driver_data;
};

struct pci_error_handlers {
	int (*error_detected)(struct pci_dev *, const struct pci_device_id *);
	void (*slot_reset)(struct pci_dev *);
	void (*resume)(struct pci_dev *);
};

struct pci_driver {
	const char *name;
	const struct pci_device_id *id_table;
	int (*probe)(struct pci_dev *, const struct pci_device_id *);
	void (*remove)(struct pci_dev *);
	void (*shutdown)(struct pci_dev *);
	struct device_driver driver;
	const struct pci_error_handlers *err_handler;
};

#define PM_OPS
#define DEFINE_SIMPLE_DEV_PM_OPS(name, suspend_fn, resume_fn) \
	const struct { \
		int (*suspend)(struct device *); \
		int (*resume)(struct device *); \
	} name = { (suspend_fn), (resume_fn) }
#define pm_sleep_ptr(ptr) ((const void *)(ptr))
#define SIMPLE_DEV_PM_OPS(name, suspend_fn, resume_fn) \
	const struct { \
		int (*suspend)(struct device *); \
		int (*resume)(struct device *); \
	} name = { (suspend_fn), (resume_fn) }

int pci_register_driver(struct pci_driver *driver);
void pci_unregister_driver(struct pci_driver *driver);
int pci_enable_device(struct pci_dev *dev);
int pci_enable_device_mem(struct pci_dev *dev);
void pci_disable_device(struct pci_dev *dev);
void pci_set_master(struct pci_dev *dev);
int pci_clear_mwi(struct pci_dev *dev);
int pci_set_mwi(struct pci_dev *dev);
int pci_request_selected_regions(struct pci_dev *dev, int bars, const char *name);
void pci_release_selected_regions(struct pci_dev *dev, int bars);
int pci_select_bars(struct pci_dev *dev, unsigned long flags);
int pci_read_config_word(struct pci_dev *dev, int where, u16 *val);
int pci_write_config_word(struct pci_dev *dev, int where, u16 val);
int pci_save_state(struct pci_dev *dev);
int pci_set_power_state(struct pci_dev *dev, int state);
int pci_enable_wake(struct pci_dev *dev, int state, bool enable);
int pci_wake_from_d3(struct pci_dev *dev, bool enable);
int device_can_wakeup(struct device *dev);
void device_set_wakeup_enable(struct device *dev, bool enable);
void *pci_get_drvdata(struct pci_dev *dev);
void pci_set_drvdata(struct pci_dev *dev, void *data);
const char *pci_name(const struct pci_dev *dev);
int pci_channel_offline(struct pci_dev *dev);
unsigned long pci_resource_start(struct pci_dev *dev, int bar);
unsigned long pci_resource_len(struct pci_dev *dev, int bar);
unsigned long pci_resource_flags(struct pci_dev *dev, int bar);
int pcix_get_mmrbc(struct pci_dev *dev);
void pcix_set_mmrbc(struct pci_dev *dev, int mmrbc);
struct pci_dev *to_pci_dev(struct device *dev);
#define SET_NETDEV_DEV(dev, pdev) ((void)(dev), (void)(pdev))
#define PCI_DEVICE_TABLE
#define MODULE_DEVICE_TABLE(type, name)

/* ---------------------------------------------------------------------- */
/* DMA                                                                     */
/* ---------------------------------------------------------------------- */

#define DMA_BIT_MASK(n) (((n) == 64) ? ~0ULL : ((1ULL << (n)) - 1))
#define DMA_TO_DEVICE 1
#define DMA_FROM_DEVICE 2
#define DMA_BIDIRECTIONAL 0
#define DMA_NONE 3
#define dma_wmb() barrier()
#define dma_rmb() barrier()

void *dma_alloc_coherent(struct device *dev, size_t size,
			 dma_addr_t *dma_handle, gfp_t flag);
void dma_free_coherent(struct device *dev, size_t size, void *cpu_addr,
		       dma_addr_t dma_handle);
dma_addr_t dma_map_single(struct device *dev, void *ptr, size_t size,
			  int direction);
void dma_unmap_single(struct device *dev, dma_addr_t dma_addr, size_t size,
		      int direction);
dma_addr_t dma_map_page(struct device *dev, struct page *page, size_t offset,
			size_t size, int direction);
void dma_unmap_page(struct device *dev, dma_addr_t dma_addr, size_t size,
		    int direction);
void dma_sync_single_for_cpu(struct device *dev, dma_addr_t dma_addr,
			     size_t size, int direction);
void dma_sync_single_for_device(struct device *dev, dma_addr_t dma_addr,
				size_t size, int direction);
int dma_mapping_error(struct device *dev, dma_addr_t dma_addr);
int dma_set_mask_and_coherent(struct device *dev, u64 mask);
int dma_set_coherent_mask(struct device *dev, u64 mask);
int dma_set_mask(struct device *dev, u64 mask);
#define DMA_ATTR_SKIP_CPU_SYNC 0

/* ---------------------------------------------------------------------- */
/* Pages and skbs                                                          */
/* ---------------------------------------------------------------------- */

#define PAGE_SIZE 4096
#define PAGE_SHIFT 12

struct page {
	unsigned char *addr;
};

struct page *alloc_page(gfp_t flags);
void put_page(struct page *page);
void *page_address(const struct page *page);
unsigned long page_to_phys(const struct page *page);
struct page *virt_to_page(const void *addr);
unsigned long offset_in_page(const void *addr);

typedef struct {
	struct page *page;
	unsigned int offset;
	unsigned int size;
} skb_frag_t;

struct skb_shared_info {
	unsigned int nr_frags;
	unsigned int gso_size;
	unsigned int gso_segs;
	skb_frag_t frags[MAX_SKB_FRAGS];
};

struct sk_buff {
	struct sk_buff *next;
	struct sk_buff *prev;
	struct net_device *dev;
	unsigned char *head;
	unsigned char *data;
	unsigned char *tail;
	unsigned char *end;
	unsigned int len;
	unsigned int data_len;
	unsigned int truesize;
	__be16 protocol;
	unsigned int ip_summed;
	unsigned int csum_offset;
	unsigned int csum_start;
	unsigned int no_fcs;
	int own_shinfo;
	struct skb_shared_info *shinfo;
	unsigned char cb[48];
};

#define CHECKSUM_NONE 0
#define CHECKSUM_UNNECESSARY 1
#define CHECKSUM_COMPLETE 2
#define CHECKSUM_PARTIAL 3

struct sk_buff *alloc_skb(unsigned int size, gfp_t priority);
struct sk_buff *netdev_alloc_skb(struct net_device *dev, unsigned int length);
struct sk_buff *napi_alloc_skb(struct napi_struct *napi, unsigned int length);
void kfree_skb(struct sk_buff *skb);
void dev_kfree_skb(struct sk_buff *skb);
void dev_kfree_skb_any(struct sk_buff *skb);
struct sk_buff *napi_build_skb(void *data, unsigned int frag_size);
void napi_consume_skb(struct sk_buff *skb, int budget);
void napi_free_frags(struct napi_struct *napi);
struct sk_buff *napi_get_frags(struct napi_struct *napi);
void skb_free_frag(void *addr);
unsigned char *skb_put(struct sk_buff *skb, unsigned int len);
void *skb_put_data(struct sk_buff *skb, const void *data, unsigned int len);
void skb_reserve(struct sk_buff *skb, unsigned int len);
unsigned char *skb_pull(struct sk_buff *skb, unsigned int len);
void skb_trim(struct sk_buff *skb, unsigned int len);
int pskb_trim(struct sk_buff *skb, unsigned int len);
void *__pskb_pull_tail(struct sk_buff *skb, int delta);
int skb_cow_head(struct sk_buff *skb, unsigned int headroom);
unsigned int skb_headlen(const struct sk_buff *skb);
unsigned char *skb_tail_pointer(const struct sk_buff *skb);
struct skb_shared_info *skb_shinfo(const struct sk_buff *skb);
int skb_is_gso(const struct sk_buff *skb);
int skb_is_gso_v6(const struct sk_buff *skb);
unsigned int skb_tcp_all_headers(const struct sk_buff *skb);
void skb_fill_page_desc(struct sk_buff *skb, int i, struct page *page,
			int off, int size);
int skb_checksum_none_assert(const struct sk_buff *skb);
unsigned int skb_checksum_start_offset(const struct sk_buff *skb);
int skb_network_offset(const struct sk_buff *skb);
int skb_transport_offset(const struct sk_buff *skb);
int skb_vlan_tag_present(const struct sk_buff *skb);
u16 skb_vlan_tag_get(const struct sk_buff *skb);
void skb_tx_timestamp(struct sk_buff *skb);
int eth_skb_pad(struct sk_buff *skb);
void *netdev_alloc_frag(unsigned int fragsz);

static inline unsigned int skb_frag_size(const skb_frag_t *frag)
{
	return frag->size;
}

static inline struct page *skb_frag_page(const skb_frag_t *frag)
{
	return frag->page;
}

static inline dma_addr_t skb_frag_dma_map(struct device *dev,
					  const skb_frag_t *frag,
					  size_t offset, size_t size,
					  int direction)
{
	(void)frag;
	(void)offset;
	return dma_map_single(dev, page_address(frag->page), size, direction);
}

static inline struct iphdr *ip_hdr(const struct sk_buff *skb)
{
	return (struct iphdr *)skb->data;
}

static inline struct ipv6hdr *ipv6_hdr(const struct sk_buff *skb)
{
	return (struct ipv6hdr *)skb->data;
}

static inline struct tcphdr *tcp_hdr(const struct sk_buff *skb)
{
	return (struct tcphdr *)(skb->data + skb_network_offset(skb) + 20);
}

static inline struct udphdr *udp_hdr(const struct sk_buff *skb)
{
	return (struct udphdr *)(skb->data + skb_network_offset(skb) + 20);
}

/* ---------------------------------------------------------------------- */
/* net_device and NAPI                                                     */
/* ---------------------------------------------------------------------- */

#define IFNAMSIZ 16
#define IFF_UP 0x1
#define IFF_BROADCAST 0x2
#define IFF_PROMISC 0x100
#define IFF_ALLMULTI 0x200
#define IFF_MULTICAST 0x1000
#define IFF_SUPP_NOFCS 0x00080000
#define IFF_UNICAST_FLT 0x00020000
#define IFF_LIVE_ADDR_CHANGE 0
#define NET_SKB_PAD 32
#define PCI_VENDOR_ID_VMWARE 0x15ad
#define PCI_COMMAND_INVALIDATE 0x0010
#define fallthrough __attribute__((fallthrough))
#define NETDEV_TX_OK 0
#define NETDEV_TX_BUSY 16
#define NETDEV_ALIGN 32
#define ETHTOOL_F_UNSUPPORTED 0
enum netdev_tx {
	NETDEV_TX_OK_ENUM = 0,
};
typedef enum netdev_tx netdev_tx_t;
#define NETIF_F_SG (1UL << 0)
#define NETIF_F_IP_CSUM (1UL << 1)
#define NETIF_F_IPV6_CSUM (1UL << 2)
#define NETIF_F_HW_VLAN_CTAG_RX (1UL << 3)
#define NETIF_F_HW_VLAN_CTAG_TX (1UL << 4)
#define NETIF_F_HW_VLAN_CTAG_FILTER (1UL << 5)
#define NETIF_F_RXCSUM (1UL << 6)
#define NETIF_F_TSO (1UL << 7)
#define NETIF_F_TSO6 (1UL << 8)
#define NETIF_F_HIGHDMA (1UL << 9)
#define NETIF_F_ALL_TSO (NETIF_F_TSO | NETIF_F_TSO6)
#define NETIF_F_GRO (1UL << 10)
#define NETIF_F_RXALL (1UL << 11)
#define NETIF_F_HW_CSUM (1UL << 12)
#define NETIF_F_ALL_CSUM (NETIF_F_IP_CSUM | NETIF_F_IPV6_CSUM | NETIF_F_HW_CSUM)
#define NETIF_F_RXFCS (1UL << 13)
#define NETIF_F_HW_VLAN_CTAG_TX (1UL << 4)

struct net_device_stats {
	unsigned long rx_packets;
	unsigned long tx_packets;
	unsigned long rx_bytes;
	unsigned long tx_bytes;
	unsigned long rx_errors;
	unsigned long tx_errors;
	unsigned long rx_dropped;
	unsigned long tx_dropped;
	unsigned long multicast;
	unsigned long collisions;
	unsigned long rx_length_errors;
	unsigned long rx_over_errors;
	unsigned long rx_crc_errors;
	unsigned long rx_frame_errors;
	unsigned long rx_fifo_errors;
	unsigned long rx_missed_errors;
	unsigned long tx_aborted_errors;
	unsigned long tx_carrier_errors;
	unsigned long tx_fifo_errors;
	unsigned long tx_heartbeat_errors;
	unsigned long tx_window_errors;
	unsigned long rx_compressed;
	unsigned long tx_compressed;
};

struct netdev_queue {
	unsigned long state;
};
struct napi_struct {
	int (*poll)(struct napi_struct *, int);
	int weight;
	int pending;
	int enabled;
	void *dev;
};

struct net_device_ops {
	int (*ndo_init)(struct net_device *);
	void (*ndo_uninit)(struct net_device *);
	int (*ndo_open)(struct net_device *);
	int (*ndo_stop)(struct net_device *);
	netdev_tx_t (*ndo_start_xmit)(struct sk_buff *, struct net_device *);
	int (*ndo_set_mac_address)(struct net_device *, void *);
	void (*ndo_set_rx_mode)(struct net_device *);
	int (*ndo_change_mtu)(struct net_device *, int);
	void (*ndo_tx_timeout)(struct net_device *);
	int (*ndo_do_ioctl)(struct net_device *, struct ifreq *, int);
	int (*ndo_eth_ioctl)(struct net_device *, struct ifreq *, int);
	int (*ndo_validate_addr)(struct net_device *);
	netdev_features_t (*ndo_fix_features)(struct net_device *,
					      netdev_features_t);
	void (*ndo_poll_controller)(struct net_device *);
	int (*ndo_set_features)(struct net_device *, unsigned long);
	int (*ndo_vlan_rx_add_vid)(struct net_device *, __be16, u16);
	int (*ndo_vlan_rx_kill_vid)(struct net_device *, __be16, u16);
};

struct net_device {
	char name[IFNAMSIZ];
	unsigned char dev_addr[ETH_ALEN];
	unsigned char addr_len;
	unsigned int flags;
	unsigned int priv_flags;
	unsigned int mtu;
	unsigned int min_mtu;
	unsigned int max_mtu;
	unsigned int watchdog_timeo;
	unsigned long features;
	unsigned long hw_features;
	unsigned long vlan_features;
	const struct net_device_ops *netdev_ops;
	const struct ethtool_ops *ethtool_ops;
	struct net_device_stats stats;
	struct napi_struct napi;
	struct netdev_queue tx_queue;
	unsigned char *priv;
	struct list_head mc;
	struct list_head uc;
	int mc_count;
	int uc_count;
	int reg_state;
	int carrier;
	int queue_stopped;
	int tx_disable;
	struct device dev;
};

struct net_device *alloc_etherdev(int sizeof_priv);
struct net_device *alloc_netdev(int sizeof_priv, const char *name,
				void (*setup)(struct net_device *));
void free_netdev(struct net_device *dev);
int register_netdev(struct net_device *dev);
void unregister_netdev(struct net_device *dev);
void *netdev_priv(const struct net_device *dev);
void netif_carrier_on(struct net_device *dev);
void netif_carrier_off(struct net_device *dev);
int netif_carrier_ok(const struct net_device *dev);
void netif_start_queue(struct net_device *dev);
void netif_stop_queue(struct net_device *dev);
void netif_wake_queue(struct net_device *dev);
int netif_queue_stopped(const struct net_device *dev);
int netif_running(const struct net_device *dev);
void netif_tx_disable(struct net_device *dev);
void netif_device_attach(struct net_device *dev);
void netif_device_detach(struct net_device *dev);
int netif_xmit_stopped(const struct netdev_queue *queue);
struct netdev_queue *netdev_get_tx_queue(const struct net_device *dev,
					 unsigned int index);
void netdev_sent_queue(struct net_device *dev, unsigned int bytes);
void netdev_completed_queue(struct net_device *dev, unsigned int pkts,
			    unsigned int bytes);
void netdev_reset_queue(struct net_device *dev);
int netdev_xmit_more(void);
unsigned int netdev_uc_count(const struct net_device *dev);
void netif_napi_add(struct net_device *dev, struct napi_struct *napi,
		    int (*poll)(struct napi_struct *, int));
void netif_napi_del(struct napi_struct *napi);
void napi_enable(struct napi_struct *napi);
void napi_disable(struct napi_struct *napi);
int napi_schedule_prep(struct napi_struct *napi);
void __napi_schedule(struct napi_struct *napi);
#define napi_schedule(napi) \
	do { if (napi_schedule_prep(napi)) __napi_schedule(napi); } while (0)
void napi_complete(struct napi_struct *napi);
int napi_complete_done(struct napi_struct *napi, int work);
int napi_gro_receive(struct napi_struct *napi, struct sk_buff *skb);
int napi_gro_frags(struct napi_struct *napi);
int netif_receive_skb(struct sk_buff *skb);
void netif_rx(struct sk_buff *skb);
void netif_rx_ni(struct sk_buff *skb);
#define smp_mb__after_netif_stop_queue() barrier()

#define netdev_for_each_mc_addr(mclist, dev) \
	for (mclist = NULL; mclist != NULL; mclist = NULL)
#define netdev_for_each_uc_addr(uclist, dev) \
	for (uclist = NULL; uclist != NULL; uclist = NULL)

#define netdev_WARN_ONCE(dev, condition, format, ...) \
	do { if (condition) printk(format, ##__VA_ARGS__); } while (0)

/* ---------------------------------------------------------------------- */
/* Ethernet helpers                                                        */
/* ---------------------------------------------------------------------- */

struct ethhdr {
	unsigned char h_dest[ETH_ALEN];
	unsigned char h_source[ETH_ALEN];
	__be16 h_proto;
};

int is_multicast_ether_addr(const unsigned char *addr);
int is_broadcast_ether_addr(const unsigned char *addr);
int is_valid_ether_addr(const unsigned char *addr);
void eth_hw_addr_set(struct net_device *dev, const unsigned char *addr);
__be16 eth_type_trans(struct sk_buff *skb, struct net_device *dev);
int eth_validate_addr(struct net_device *dev);

/* ---------------------------------------------------------------------- */
/* IP headers (only the fields used by the checksum helpers)               */
/* ---------------------------------------------------------------------- */

struct in_addr {
	u32 s_addr;
};

struct in6_addr {
	u8 s6_addr[16];
};

struct iphdr {
	u8 ihl_version;
	u8 tos;
	__be16 tot_len;
	__be16 id;
	__be16 frag_off;
	u8 ttl;
	u8 protocol;
	__be16 check;
	__be32 saddr;
	__be32 daddr;
};

struct ipv6hdr {
	u8 priority_version;
	u8 flow_lbl[3];
	__be16 payload_len;
	u8 nexthdr;
	u8 hop_limit;
	struct in6_addr saddr;
	struct in6_addr daddr;
};

struct tcphdr {
	__be16 source;
	__be16 dest;
	__be32 seq;
	__be32 ack_seq;
	u16 res1_doff;
	__be16 window;
	__be16 check;
	__be16 urg_ptr;
};

struct udphdr {
	__be16 source;
	__be16 dest;
	__be16 len;
	__be16 check;
};

static inline u32 csum_tcpudp_magic(__be32 saddr, __be32 daddr,
				    unsigned short len,
				    unsigned short proto,
				    unsigned int sum)
{
	(void)saddr;
	(void)daddr;
	(void)len;
	(void)proto;
	return sum;
}

static inline int tcp_v6_gso_csum_prep(struct sk_buff *skb)
{
	(void)skb;
	return 0;
}

/* ---------------------------------------------------------------------- */
/* ethtool                                                                 */
/* ---------------------------------------------------------------------- */

#define ETHTOOL_GSET 0x1
#define ETHTOOL_SSET 0x2
#define ETHTOOL_GDRVINFO 0x3
#define ETHTOOL_GREGS 0x4
#define ETHTOOL_GWOL 0x5
#define ETHTOOL_SWOL 0x6
#define ETHTOOL_GMSGLVL 0x7
#define ETHTOOL_SMSGLVL 0x8
#define ETHTOOL_NWAY_RST 0x9
#define ETHTOOL_GLINK 0x0a
#define ETHTOOL_GEEPROM 0x0b
#define ETHTOOL_SEEPROM 0x0c
#define ETHTOOL_GCOALESCE 0x0e
#define ETHTOOL_SCOALESCE 0x0f
#define ETHTOOL_GRINGPARAM 0x10
#define ETHTOOL_SRINGPARAM 0x11
#define ETHTOOL_GPAUSEPARAM 0x12
#define ETHTOOL_SPAUSEPARAM 0x13
#define ETHTOOL_GRXCSUM 0x14
#define ETHTOOL_SRXCSUM 0x15
#define ETHTOOL_GTXCSUM 0x16
#define ETHTOOL_STXCSUM 0x17
#define ETHTOOL_GSG 0x18
#define ETHTOOL_SSG 0x19
#define ETHTOOL_TEST 0x1a
#define ETHTOOL_GSTRINGS 0x1b
#define ETHTOOL_PHYS_ID 0x1c
#define ETHTOOL_GSTATS 0x1d
#define ETHTOOL_GTSO 0x1e
#define ETHTOOL_STSO 0x1f
#define ETHTOOL_GPERMADDR 0x20
#define ETHTOOL_GUFO 0x21
#define ETHTOOL_SUFO 0x22
#define ETHTOOL_GGSO 0x23
#define ETHTOOL_SGSO 0x24
#define ETHTOOL_GFLAGS 0x25
#define ETHTOOL_SFLAGS 0x26
#define ETHTOOL_GPFLAGS 0x27
#define ETHTOOL_SPFLAGS 0x28
#define ETHTOOL_GRXFH 0x29
#define ETHTOOL_SRXFH 0x2a
#define ETHTOOL_GGRO 0x2b
#define ETHTOOL_SGRO 0x2c
#define ETHTOOL_GRXRINGS 0x2d
#define ETHTOOL_GRXCLSRLCNT 0x2e
#define ETHTOOL_GSSET_INFO 0x37
#define ETHTOOL_GCHANNELS 0x3c
#define ETHTOOL_GCOALESCE 0x0e
#define ETHTOOL_GEEE 0x44
#define ETHTOOL_SEEE 0x45
#define ETHTOOL_GLINKSETTINGS 0x4c
#define ETHTOOL_SLINKSETTINGS 0x4d
#define ETHTOOL_ETH_SS_TEST 0
#define ETHTOOL_ETH_SS_STATS 1
#define ETHTOOL_FWVERS_LEN 32
#define ETH_GSTRING_LEN 32
#define PORT_TP 0x00
#define PORT_FIBRE 0x03
#define PORT_OTHER 0xff
#define ETH_TP_MDI_INVALID 0x00
#define ETH_TP_MDI 0x01
#define ETH_TP_MDI_X 0x02
#define ETH_TP_MDI_AUTO 0x03
#define ETHTOOL_BUSINFO_LEN 32
#define ETHTOOL_EROMVERS_LEN 32
#define SPEED_10 10
#define SPEED_100 100
#define SPEED_1000 1000
#define SPEED_UNKNOWN -1
#define DUPLEX_HALF 0x00
#define DUPLEX_FULL 0x01
#define DUPLEX_UNKNOWN 0xff
#define AUTONEG_DISABLE 0x00
#define AUTONEG_ENABLE 0x01
#define ETH_SS_TEST 0
#define ETH_SS_STATS 1
#define SUPPORTED_10baseT_Half (1 << 0)
#define SUPPORTED_10baseT_Full (1 << 1)
#define SUPPORTED_100baseT_Half (1 << 2)
#define SUPPORTED_100baseT_Full (1 << 3)
#define SUPPORTED_1000baseT_Half (1 << 4)
#define SUPPORTED_1000baseT_Full (1 << 5)
#define SUPPORTED_Autoneg (1 << 6)
#define SUPPORTED_TP (1 << 7)
#define SUPPORTED_FIBRE (1 << 8)
#define ADVERTISED_10baseT_Half (1 << 0)
#define ADVERTISED_10baseT_Full (1 << 1)
#define ADVERTISED_100baseT_Half (1 << 2)
#define ADVERTISED_100baseT_Full (1 << 3)
#define ADVERTISED_1000baseT_Half (1 << 4)
#define ADVERTISED_1000baseT_Full (1 << 5)
#define ADVERTISED_Autoneg (1 << 6)
#define ADVERTISED_TP (1 << 7)
#define ADVERTISED_FIBRE (1 << 8)
#define ETHTOOL_COALESCE_RX_USECS (1 << 0)
#define ETHTOOL_COALESCE_TX_USECS (1 << 1)
#define ETHTOOL_COALESCE_MAX_FRAMES (1 << 2)
#define ETHTOOL_COALESCE_USE_ADAPTIVE (1 << 3)
#define ETHTOOL_COALESCE_PKT_RATE (1 << 4)
#define ETHTOOL_LINK_MODE_10baseT_Half_BIT 0
#define ETHTOOL_LINK_MODE_10baseT_Full_BIT 1
#define ETHTOOL_LINK_MODE_100baseT_Half_BIT 2
#define ETHTOOL_LINK_MODE_100baseT_Full_BIT 3
#define ETHTOOL_LINK_MODE_1000baseT_Half_BIT 4
#define ETHTOOL_LINK_MODE_1000baseT_Full_BIT 5
#define ETHTOOL_LINK_MODE_Autoneg_BIT 6
#define ETHTOOL_LINK_MODE_TP_BIT 7
#define ETHTOOL_LINK_MODE_FIBRE_BIT 8
#define linkmode_set_bit(nr, mask) set_bit((nr), (mask))
#define linkmode_test_bit(nr, mask) test_bit((nr), (mask))
#define linkmode_zero(mask) do { (mask)[0] = 0; } while (0)

struct ethtool_drvinfo {
	u32 cmd;
	char driver[32];
	char version[32];
	char fw_version[ETHTOOL_FWVERS_LEN];
	char bus_info[ETHTOOL_BUSINFO_LEN];
	char erom_version[ETHTOOL_EROMVERS_LEN];
	char reserved2[12];
	u32 n_priv_flags;
	u32 n_stats;
	u32 testinfo_len;
	u32 eedump_len;
	u32 regdump_len;
};

struct ethtool_regs {
	u32 cmd;
	u32 version;
	u32 len;
	u8 data[0];
};

struct ethtool_wolinfo {
	u32 cmd;
	u32 supported;
	u32 wolopts;
	u8 sopass[6];
};

struct ethtool_eeprom {
	u32 cmd;
	u32 magic;
	u32 offset;
	u32 len;
	u8 data[0];
};

struct ethtool_coalesce {
	u32 cmd;
	u32 rx_coalesce_usecs;
	u32 rx_max_coalesced_frames;
	u32 rx_coalesce_usecs_irq;
	u32 rx_max_coalesced_frames_irq;
	u32 tx_coalesce_usecs;
	u32 tx_max_coalesced_frames;
	u32 tx_coalesce_usecs_irq;
	u32 tx_max_coalesced_frames_irq;
	u32 stats_block_coalesce_usecs;
	u32 use_adaptive_rx_coalesce;
	u32 use_adaptive_tx_coalesce;
	u32 pkt_rate_low;
	u32 rx_coalesce_usecs_low;
	u32 rx_max_coalesced_frames_low;
	u32 tx_coalesce_usecs_low;
	u32 tx_max_coalesced_frames_low;
	u32 pkt_rate_high;
	u32 rx_coalesce_usecs_high;
	u32 rx_max_coalesced_frames_high;
	u32 tx_coalesce_usecs_high;
	u32 tx_max_coalesced_frames_high;
	u32 rate_sample_interval;
};

struct ethtool_ringparam {
	u32 cmd;
	u32 rx_max_pending;
	u32 rx_mini_max_pending;
	u32 rx_jumbo_max_pending;
	u32 tx_max_pending;
	u32 rx_pending;
	u32 rx_mini_pending;
	u32 rx_jumbo_pending;
	u32 tx_pending;
};

struct ethtool_pauseparam {
	u32 cmd;
	u32 autoneg;
	u32 rx_pause;
	u32 tx_pause;
};

struct ethtool_test {
	u32 cmd;
	u32 flags;
	u32 reserved;
	u32 len;
	u64 data[0];
};

struct ethtool_stats {
	u32 cmd;
	u32 n_stats;
	u64 data[0];
};

struct ethtool_strings {
	u32 cmd;
	u32 string_set;
	u32 len;
	u8 data[0];
};

struct ethtool_gstrings {
	u32 cmd;
	u32 string_set;
	u32 len;
	u8 data[0];
};

struct ethtool_sset_info {
	u32 cmd;
	u32 reserved;
	u64 sset_mask;
	u32 data[0];
};

struct ethtool_link_ksettings {
	struct {
		u32 speed;
		u8 duplex;
		u8 autoneg;
		u8 port;
		u8 phy_address;
		u8 transceiver;
		u8 eth_tp_mdix;
		u8 eth_tp_mdix_ctrl;
	} base;
	struct {
		unsigned long valid;
		unsigned long advertising;
		unsigned long supported;
		unsigned long lp_advertising;
	} link_modes;
};

struct ethtool_cmd {
	u32 cmd;
	u32 supported;
	u32 advertising;
	u16 speed;
	u8 duplex;
	u8 port;
	u8 phy_address;
	u8 transceiver;
	u8 autoneg;
	u8 mdio_support;
	u32 maxtxpkt;
	u32 maxrxpkt;
	u16 speed_hi;
	u8 eth_tp_mdix;
	u8 eth_tp_mdix_ctrl;
	u32 lp_advertising;
	u32 reserved[2];
};

struct ethtool_ops {
	u32 (*get_link)(struct net_device *);
	int (*get_link_ksettings)(struct net_device *,
				  struct ethtool_link_ksettings *);
	int (*set_link_ksettings)(struct net_device *,
				  const struct ethtool_link_ksettings *);
	void (*get_drvinfo)(struct net_device *, struct ethtool_drvinfo *);
	int (*get_regs_len)(struct net_device *);
	void (*get_regs)(struct net_device *, struct ethtool_regs *, void *);
	void (*get_wol)(struct net_device *, struct ethtool_wolinfo *);
	int (*set_wol)(struct net_device *, struct ethtool_wolinfo *);
	u32 (*get_msglevel)(struct net_device *);
	void (*set_msglevel)(struct net_device *, u32);
	int (*nway_reset)(struct net_device *);
	int (*get_eeprom_len)(struct net_device *);
	int (*get_eeprom)(struct net_device *, struct ethtool_eeprom *, u8 *);
	int (*set_eeprom)(struct net_device *, struct ethtool_eeprom *, u8 *);
	int (*get_coalesce)(struct net_device *, struct ethtool_coalesce *);
	int (*set_coalesce)(struct net_device *, struct ethtool_coalesce *);
	void (*get_ringparam)(struct net_device *, struct ethtool_ringparam *);
	int (*set_ringparam)(struct net_device *, struct ethtool_ringparam *);
	void (*get_pauseparam)(struct net_device *, struct ethtool_pauseparam *);
	int (*set_pauseparam)(struct net_device *, struct ethtool_pauseparam *);
	void (*self_test)(struct net_device *, struct ethtool_test *, u64 *);
	void (*get_strings)(struct net_device *, u32, u8 *);
	int (*set_phys_id)(struct net_device *, enum ethtool_phys_id_state);
	void (*get_ethtool_stats)(struct net_device *, struct ethtool_stats *,
				  u64 *);
	int (*get_sset_count)(struct net_device *, int);
	int (*get_ts_info)(struct net_device *, struct ethtool_ts_info *);
	u32 supported_coalesce_params;
};

enum ethtool_phys_id_state {
	ETHTOOL_ID_INACTIVE = 0,
	ETHTOOL_ID_ACTIVE,
	ETHTOOL_ID_ON,
	ETHTOOL_ID_OFF,
};

struct ethtool_ts_info {
	u32 cmd;
	u32 so_timestamping;
	int phc_index;
	u32 tx_types;
	u32 tx_reserved[3];
	u32 rx_filters;
	u32 rx_reserved[3];
};

void ethtool_convert_legacy_u32_to_link_mode(unsigned long *mask, u32 legacy);
void ethtool_convert_link_mode_to_legacy_u32(u32 *legacy,
					     const unsigned long *mask);
int ethtool_op_get_ts_info(struct net_device *dev, struct ethtool_ts_info *info);

/* ---------------------------------------------------------------------- */
/* Interrupts                                                              */
/* ---------------------------------------------------------------------- */

#define IRQF_SHARED 0x00000080
#define IRQF_PROBE_SHARED 0
#define IRQF_TRIGGER_RISING 0x00000001
#define ETH_TEST_FL_OFFLINE 0x0001
#define ETH_TEST_FL_FAILED 0x0002
#define WAKE_PHY 0x00000001
#define WAKE_UCAST 0x00000002
#define WAKE_MCAST 0x00000004
#define WAKE_BCAST 0x00000008
#define WAKE_ARP 0x00000010
#define WAKE_MAGIC 0x00000020
#define WAKE_MAGICSECURE 0x00000040
#define WAKE_FILTER 0x00000080
typedef irqreturn_t (*irq_handler_t)(int, void *);
int request_irq(unsigned int irq, irq_handler_t handler, unsigned long flags,
		const char *name, void *dev);
void free_irq(unsigned int irq, void *dev_id);
void enable_irq(unsigned int irq);
void disable_irq(unsigned int irq);
void disable_hardirq(unsigned int irq);
void synchronize_irq(unsigned int irq);

/* ---------------------------------------------------------------------- */
/* MII                                                                     */
/* ---------------------------------------------------------------------- */

#define MII_BMCR 0x00
#define MII_BMSR 0x01
#define MII_PHYSID1 0x02
#define MII_PHYSID2 0x03
#define MII_ADVERTISE 0x04
#define MII_LPA 0x05
#define MII_EXPANSION 0x06
#define MII_ESTATUS 0x0f
#define MII_CTRL1000 0x09
#define MII_STAT1000 0x0a
#define MII_MMD_CTRL 0x0d
#define MII_MMD_DATA 0x0e
#define BMCR_RESET 0x8000
#define BMCR_ANENABLE 0x1000
#define BMCR_ANRESTART 0x0200
#define BMCR_FULLDPLX 0x0100
#define BMCR_SPEED100 0x2000
#define BMCR_SPEED1000 0x0040
#define BMSR_LSTATUS 0x0004
#define BMSR_ANEGCOMPLETE 0x0020
#define ADVERTISE_10HALF 0x0020
#define ADVERTISE_10FULL 0x0040
#define ADVERTISE_100HALF 0x0080
#define ADVERTISE_100FULL 0x0100
#define ADVERTISE_1000FULL 0x0200
#define ADVERTISE_1000HALF 0x0400
#define ADVERTISE_PAUSE_CAP 0x0400
#define ADVERTISE_PAUSE_ASYM 0x0800
#define LPA_PAUSE_CAP 0x0400
#define LPA_PAUSE_ASYM 0x0800
#define LPA_1000FULL 0x0200
#define LPA_1000HALF 0x0100
#define EXPANSION_NWAY 0x0001
#define ESTATUS_1000_TFULL 0x0200
#define ESTATUS_1000_THALF 0x0100
#define MII_LED_CONTROL 0x1f
#define IF_MII(rq) ((struct mii_ioctl_data *)(&(rq)->ifr_data))
#define if_mii(rq) IF_MII(rq)
int strscpy(char *dst, const char *src, size_t size);
#define SIOCGMIIPHY 0x8947
#define SIOCGMIIREG 0x8948
#define SIOCSMIIREG 0x8949

struct mii_ioctl_data {
	u16 phy_id;
	u16 reg_num;
	u16 val_in;
	u16 val_out;
};

struct ifreq {
	char ifr_name[IFNAMSIZ];
	union {
		struct mii_ioctl_data mii;
		int ifr_ifindex;
	} ifr_ifru;
#define ifr_data ifr_ifru
#define ifr_mii ifr_ifru.mii
};

/* ---------------------------------------------------------------------- */
/* VLAN                                                                    */
/* ---------------------------------------------------------------------- */

static inline __be16 vlan_get_protocol(const struct sk_buff *skb)
{
	return skb->protocol;
}

static inline void __vlan_hwaccel_put_tag(struct sk_buff *skb, __be16 proto,
					  u16 tag)
{
	(void)skb;
	(void)proto;
	(void)tag;
}

/* ---------------------------------------------------------------------- */
/* Logging                                                                 */
/* ---------------------------------------------------------------------- */

int printk(const char *format, ...);
void kpi_log(const char *format, ...);
void print_hex_dump(const char *level, const char *prefix, int prefix_type,
		    int rowsize, int groupsize, const void *buf, size_t len,
		    bool ascii);
int net_ratelimit(void);

#define KERN_ERR ""
#define KERN_INFO ""
#define pr_err(format, ...) printk(format, ##__VA_ARGS__)
#define pr_info(format, ...) printk(format, ##__VA_ARGS__)
#define pr_debug(format, ...) printk(format, ##__VA_ARGS__)
#define pr_warn(format, ...) printk(format, ##__VA_ARGS__)
#define dev_err(dev, format, ...) printk(format, ##__VA_ARGS__)
#define dev_info(dev, format, ...) printk(format, ##__VA_ARGS__)
#define dev_warn(dev, format, ...) printk(format, ##__VA_ARGS__)
#define dev_dbg(dev, format, ...) printk(format, ##__VA_ARGS__)
#define netdev_dbg(dev, format, ...) printk(format, ##__VA_ARGS__)
#define netdev_info(dev, format, ...) printk(format, ##__VA_ARGS__)
#define netdev_err(dev, format, ...) printk(format, ##__VA_ARGS__)
#define netdev_warn(dev, format, ...) printk(format, ##__VA_ARGS__)
#define netdev_notice(dev, format, ...) printk(format, ##__VA_ARGS__)
#define WARN_ON(condition) ({ int __w = !!(condition); if (__w) printk("WARN\n"); __w; })
#define WARN_ON_ONCE(condition) WARN_ON(condition)
#define BUG() do { printk("BUG\n"); } while (0)
#define BUG_ON(condition) do { if (condition) BUG(); } while (0)
#define BUILD_BUG_ON(condition) ((void)sizeof(char[1 - 2 * !!(condition)]))

/* ---------------------------------------------------------------------- */
/* Module plumbing (single in-process driver)                              */
/* ---------------------------------------------------------------------- */

#define THIS_MODULE ((void *)0)
extern void (*kpi_module_init_fn)(void);
extern void (*kpi_module_exit_fn)(void);
#define module_init(fn) void (*kpi_module_init_fn)(void) = (fn)
#define module_exit(fn) void (*kpi_module_exit_fn)(void) = (fn)
#define MODULE_LICENSE(x)
#define MODULE_DESCRIPTION(x)
#define MODULE_AUTHOR(x)
#define MODULE_VERSION(x)
#define MODULE_PARM_DESC(name, desc)
#define module_param(name, type, perm)
#define module_param_named(name, value, type, perm)
#define module_param_array_named(name, array, type, num, perm)
#define module_param_array(name, array, num, perm)
#define MODULE_ALIAS(x)

/* ---------------------------------------------------------------------- */
/* Driver error helpers (e1000 names)                                      */
/* ---------------------------------------------------------------------- */

#define e_dev_err(adapter, format, ...) printk(format, ##__VA_ARGS__)
#define e_dev_info(adapter, format, ...) printk(format, ##__VA_ARGS__)
#define e_dev_warn(adapter, format, ...) printk(format, ##__VA_ARGS__)
#define e_err(level, format, ...) printk(format, ##__VA_ARGS__)
#define e_warn(level, format, ...) printk(format, ##__VA_ARGS__)
#define e_info(level, format, ...) printk(format, ##__VA_ARGS__)
#define e_dbg(format, ...) printk(format, ##__VA_ARGS__)
#define NETIF_MSG_DRV 0x0001
#define NETIF_MSG_PROBE 0x0002
#define NETIF_MSG_LINK 0x0004
#define NETIF_MSG_TIMER 0x0008
#define NETIF_MSG_IFDOWN 0x0010
#define NETIF_MSG_IFUP 0x0020
#define NETIF_MSG_RX_ERR 0x0040
#define NETIF_MSG_TX_ERR 0x0080
#define NETIF_MSG_TX_QUEUED 0x0100
#define NETIF_MSG_INTR 0x0200
#define NETIF_MSG_TX_DONE 0x0400
#define NETIF_MSG_RX_STATUS 0x0800
#define NETIF_MSG_PKTDATA 0x1000
#define NETIF_MSG_HW 0x2000
#define NETIF_MSG_WOL 0x4000
#define netif_msg_init(debug, default_msg) (0)
#define netif_msg_hw(adapter) (0)
#define netif_msg_rx_status(adapter) (0)
#define netif_msg_tx_done(adapter) (0)
#define netif_msg_link(adapter) (0)
#define netif_err(adapter, msglvl, dev, format, ...) printk(format, ##__VA_ARGS__)
#define netif_info(adapter, msglvl, dev, format, ...) printk(format, ##__VA_ARGS__)
#define netif_warn(adapter, msglvl, dev, format, ...) printk(format, ##__VA_ARGS__)
#define netif_notice(adapter, msglvl, dev, format, ...) printk(format, ##__VA_ARGS__)

#define prefetch(x) __builtin_prefetch(x)

/* ---------------------------------------------------------------------- */
/* Host resource interface (implemented by the Rust runtime)               */
/* ---------------------------------------------------------------------- */

struct kpi_dma_window {
	unsigned char *cpu;
	uint64_t bus;
	uint64_t len;
};

void kpi_set_resources(unsigned long bar_base, unsigned long bar_len,
		       unsigned long config_base, unsigned long config_len,
		       int irq_handle, int irq_line);
void kpi_add_dma_window(int handle, unsigned char *cpu, uint64_t bus,
			uint64_t len);
/* `DMA_SYNC` (raw 0x77, contract C22) over one DMA buffer. */
int kpi_host_dma_sync(int handle, uint64_t offset, uint64_t len, int op);
int kpi_run_driver(void);
void kpi_set_expected_mac(const unsigned char *mac);
int kpi_tx_rx_result(void);
unsigned long kpi_jiffies(void);

#endif
