// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Linux KPI implementation for the in-process driver host. The driver source
// stays upstream and unmodified; this file supplies the kernel API it calls and
// translates it to Raven's PCI BAR, DMA and IRQ handles. It is not a kernel and
// it never runs in kernel mode.

#include <linux/kpi_all.h>

#define KPI_MAX_WINDOWS 24
#define KPI_STREAM_SLOTS 384
#define KPI_STREAM_SIZE 2048
#define KPI_MAX_WORKS 32
#define KPI_ARP_LEN 42

#define KPI_DMA_SYNC_TO_DEVICE 1
#define KPI_DMA_SYNC_FROM_DEVICE 2
#define KPI_DMA_SYNC_BIDIRECTIONAL 3

struct kpi_window {
	unsigned char *cpu;
	uint64_t bus;
	uint64_t len;
	uint64_t used;
	int handle;
};

struct kpi_stream {
	unsigned char *slot;
	void *cpu;
	uint64_t bus;
	uint64_t offset;
	unsigned int size;
	int direction;
	int in_use;
	int handle;
};

static struct kpi_window kpi_windows[KPI_MAX_WINDOWS];
static int kpi_window_count;
static struct kpi_stream kpi_streams[KPI_STREAM_SLOTS];
static int kpi_stream_count;
static unsigned char *kpi_bar;
static unsigned long kpi_bar_len;
static unsigned char *kpi_config;
static unsigned long kpi_config_len;
static int kpi_irq_handle = -1;
static unsigned int kpi_irq_line;
static irq_handler_t kpi_irq_handler;
static void *kpi_irq_dev;
static struct pci_driver *kpi_driver;
static struct pci_dev kpi_pci_dev;
static struct net_device *kpi_netdev;
static struct napi_struct *kpi_napi;
static int kpi_probe_result;
static int kpi_rx_seen;
static int kpi_tx_seen;
static unsigned char kpi_rx_frame[2048];
static unsigned int kpi_rx_len;
static int kpi_work_count;
static struct work_struct *kpi_work[KPI_MAX_WORKS];
static unsigned long kpi_work_expiry[KPI_MAX_WORKS];

unsigned long jiffies = 1;
enum system_state system_state = SYSTEM_RUNNING;

/* ---------------------------------------------------------------------- */
/* Raven syscalls                                                          */
/* ---------------------------------------------------------------------- */

static long raven_syscall0(long nr)
{
	long ret;
	__asm__ __volatile__("syscall"
			     : "=a"(ret)
			     : "a"(nr)
			     : "rcx", "r11", "memory");
	return ret;
}

static long raven_syscall1(long nr, long a0)
{
	long ret;
	__asm__ __volatile__("syscall"
			     : "=a"(ret)
			     : "a"(nr), "D"(a0)
			     : "rcx", "r11", "memory");
	return ret;
}

static long raven_syscall2(long nr, long a0, long a1)
{
	long ret;
	__asm__ __volatile__("syscall"
			     : "=a"(ret)
			     : "a"(nr), "D"(a0), "S"(a1)
			     : "rcx", "r11", "memory");
	return ret;
}

static long raven_syscall3(long nr, long a0, long a1, long a2)
{
	long ret;
	__asm__ __volatile__("syscall"
			     : "=a"(ret)
			     : "a"(nr), "D"(a0), "S"(a1), "d"(a2)
			     : "rcx", "r11", "memory");
	return ret;
}

#define RAVEN_DEBUG_WRITE 0x03
#define RAVEN_NANOSLEEP 0x05
#define RAVEN_IRQ_WAIT 0x75
#define RAVEN_IRQ_ACK 0x76

static void kpi_debug_write(const char *bytes, unsigned long len)
{
	(void)raven_syscall2(RAVEN_DEBUG_WRITE, (long)bytes, (long)len);
}

/* ---------------------------------------------------------------------- */
/* Time, allocation, logging and work                                      */
/* ---------------------------------------------------------------------- */

void udelay(unsigned long usecs)
{
	(void)raven_syscall1(RAVEN_NANOSLEEP, (long)(usecs * 1000));
}

void mdelay(unsigned long msecs)
{
	(void)raven_syscall1(RAVEN_NANOSLEEP, (long)(msecs * 1000000));
}

void msleep(unsigned int msecs)
{
	mdelay(msecs);
}

int msleep_interruptible(unsigned int msecs)
{
	mdelay(msecs);
	return 0;
}

void usleep_range(unsigned long min, unsigned long max)
{
	(void)max;
	udelay(min);
}

void cond_resched(void)
{
}

unsigned long kpi_jiffies(void)
{
	return jiffies;
}

void *kmalloc(size_t size, gfp_t flags)
{
	(void)flags;
	return malloc(size ? size : 1);
}

void *kzalloc(size_t size, gfp_t flags)
{
	(void)flags;
	return calloc(1, size ? size : 1);
}

void *kcalloc(size_t n, size_t size, gfp_t flags)
{
	(void)flags;
	return calloc(n ? n : 1, size ? size : 1);
}

void *kmalloc_array(size_t n, size_t size, gfp_t flags)
{
	if (size != 0 && n > (size_t)-1 / size)
		return NULL;
	return kmalloc(n * size, flags);
}

void *vzalloc(size_t size)
{
	return calloc(1, size ? size : 1);
}

void *vmalloc(size_t size)
{
	return malloc(size ? size : 1);
}

void vfree(const void *ptr)
{
	free((void *)ptr);
}

void kfree(const void *ptr)
{
	free((void *)ptr);
}

int printk(const char *format, ...)
{
	char buffer[512];
	va_list args;
	int length;

	va_start(args, format);
	length = vsnprintf(buffer, sizeof(buffer), format, args);
	va_end(args);
	if (length < 0)
		return length;
	if (length >= (int)sizeof(buffer))
		length = (int)sizeof(buffer) - 1;
	kpi_debug_write(buffer, (unsigned long)length);
	return length;
}

void kpi_log(const char *format, ...)
{
	char buffer[512];
	va_list args;
	int length;

	va_start(args, format);
	length = vsnprintf(buffer, sizeof(buffer), format, args);
	va_end(args);
	if (length < 0)
		return;
	if (length >= (int)sizeof(buffer))
		length = (int)sizeof(buffer) - 1;
	kpi_debug_write(buffer, (unsigned long)length);
}

void print_hex_dump(const char *level, const char *prefix, int prefix_type,
		    int rowsize, int groupsize, const void *buf, size_t len,
		    bool ascii)
{
	(void)level;
	(void)prefix;
	(void)prefix_type;
	(void)rowsize;
	(void)groupsize;
	(void)buf;
	(void)len;
	(void)ascii;
}

int net_ratelimit(void)
{
	return 1;
}

int kpi_schedule_work(struct work_struct *work)
{
	int index;

	if (work == NULL)
		return 0;
	for (index = 0; index < kpi_work_count; index++) {
		if (kpi_work[index] == work)
			return 0;
	}
	if (kpi_work_count >= KPI_MAX_WORKS)
		return 0;
	kpi_work[kpi_work_count] = work;
	kpi_work_expiry[kpi_work_count] = jiffies;
	kpi_work_count++;
	work->pending = 1;
	return 1;
}

int kpi_schedule_delayed_work(struct delayed_work *work, unsigned long delay)
{
	int index;

	if (work == NULL)
		return 0;
	for (index = 0; index < kpi_work_count; index++) {
		if (kpi_work[index] == &work->work)
			return 0;
	}
	if (kpi_work_count >= KPI_MAX_WORKS)
		return 0;
	kpi_work[kpi_work_count] = &work->work;
	kpi_work_expiry[kpi_work_count] = jiffies + delay;
	kpi_work_count++;
	work->work.pending = 1;
	return 1;
}

int kpi_cancel_work(struct work_struct *work)
{
	int index;

	for (index = 0; index < kpi_work_count; index++) {
		if (kpi_work[index] == work) {
			kpi_work[index] = kpi_work[kpi_work_count - 1];
			kpi_work_expiry[index] =
				kpi_work_expiry[kpi_work_count - 1];
			kpi_work_count--;
			work->pending = 0;
			return 1;
		}
	}
	return 0;
}

static void kpi_run_work(void)
{
	int index = 0;

	while (index < kpi_work_count) {
		struct work_struct *work = kpi_work[index];
		if (time_after_eq(jiffies, kpi_work_expiry[index])) {
			kpi_work[index] = kpi_work[kpi_work_count - 1];
			kpi_work_expiry[index] =
				kpi_work_expiry[kpi_work_count - 1];
			kpi_work_count--;
			work->pending = 0;
			if (work->func != NULL)
				work->func(work);
			index = 0;
			continue;
		}
		index++;
	}
}

/* ---------------------------------------------------------------------- */
/* Pages and skbs                                                          */
/* ---------------------------------------------------------------------- */

struct page *alloc_page(gfp_t flags)
{
	struct page *page = kzalloc(sizeof(*page), flags);
	if (page != NULL)
		page->addr = calloc(1, PAGE_SIZE);
	return page;
}

void put_page(struct page *page)
{
	if (page == NULL)
		return;
	free(page->addr);
	free(page);
}

void *page_address(const struct page *page)
{
	return page == NULL ? NULL : page->addr;
}

unsigned long page_to_phys(const struct page *page)
{
	(void)page;
	return 0;
}

struct page *virt_to_page(const void *addr)
{
	struct page *page = kzalloc(sizeof(*page), GFP_KERNEL);
	if (page != NULL)
		page->addr = (unsigned char *)addr;
	return page;
}

unsigned long offset_in_page(const void *addr)
{
	return ((unsigned long)addr) & (PAGE_SIZE - 1);
}

static struct sk_buff *kpi_alloc_skb(unsigned int size)
{
	struct sk_buff *skb;
	unsigned int data_len = SKB_DATA_ALIGN(size + NET_IP_ALIGN + 64);
	unsigned char *storage;

	skb = calloc(1, sizeof(*skb));
	storage = calloc(1, data_len + sizeof(struct skb_shared_info));
	if (skb == NULL || storage == NULL) {
		free(skb);
		free(storage);
		return NULL;
	}
	skb->head = storage;
	skb->data = storage + NET_IP_ALIGN;
	skb->tail = skb->data;
	skb->end = storage + data_len;
	skb->truesize = data_len + sizeof(*skb);
	skb->shinfo = (struct skb_shared_info *)(storage + data_len);
	skb->ip_summed = CHECKSUM_NONE;
	return skb;
}

struct sk_buff *alloc_skb(unsigned int size, gfp_t priority)
{
	(void)priority;
	return kpi_alloc_skb(size);
}

struct sk_buff *netdev_alloc_skb(struct net_device *dev, unsigned int length)
{
	(void)dev;
	return kpi_alloc_skb(length);
}

struct sk_buff *napi_alloc_skb(struct napi_struct *napi, unsigned int length)
{
	(void)napi;
	return kpi_alloc_skb(length);
}

void kfree_skb(struct sk_buff *skb)
{
	if (skb == NULL)
		return;
	if (skb->own_shinfo)
		free(skb->shinfo);
	free(skb->head);
	free(skb);
}

void dev_kfree_skb(struct sk_buff *skb)
{
	kfree_skb(skb);
}

struct sk_buff *napi_build_skb(void *data, unsigned int frag_size)
{
	struct sk_buff *skb = calloc(1, sizeof(*skb));

	if (skb == NULL)
		return NULL;
	skb->shinfo = calloc(1, sizeof(*skb->shinfo));
	if (skb->shinfo == NULL) {
		free(skb);
		return NULL;
	}
	skb->own_shinfo = 1;
	skb->head = data;
	skb->data = data;
	skb->tail = data;
	skb->end = (unsigned char *)data + frag_size;
	skb->truesize = frag_size + sizeof(*skb);
	skb->ip_summed = CHECKSUM_NONE;
	return skb;
}

int strscpy(char *dst, const char *src, size_t size)
{
	size_t length;

	if (size == 0)
		return -E2BIG;
	length = strlen(src);
	if (length >= size)
		return -E2BIG;
	memcpy(dst, src, length + 1);
	return (int)length;
}

void dev_kfree_skb_any(struct sk_buff *skb)
{
	kfree_skb(skb);
}

void napi_consume_skb(struct sk_buff *skb, int budget)
{
	(void)budget;
	kfree_skb(skb);
}

void skb_free_frag(void *addr)
{
	free(addr);
}

void *netdev_alloc_frag(unsigned int fragsz)
{
	return calloc(1, fragsz != 0 ? fragsz : KPI_STREAM_SIZE);
}

unsigned char *skb_put(struct sk_buff *skb, unsigned int len)
{
	unsigned char *tail = skb->tail;
	skb->tail += len;
	skb->len += len;
	return tail;
}

void *skb_put_data(struct sk_buff *skb, const void *data, unsigned int len)
{
	unsigned char *tail = skb_put(skb, len);
	if (tail != NULL)
		memcpy(tail, data, len);
	return tail;
}

void skb_reserve(struct sk_buff *skb, unsigned int len)
{
	skb->data += len;
	skb->tail += len;
}

unsigned char *skb_pull(struct sk_buff *skb, unsigned int len)
{
	if (len > skb->len)
		return NULL;
	skb->data += len;
	skb->len -= len;
	return skb->data;
}

void skb_trim(struct sk_buff *skb, unsigned int len)
{
	if (len < skb->len) {
		skb->len = len;
		skb->tail = skb->data + len;
	}
}

int pskb_trim(struct sk_buff *skb, unsigned int len)
{
	skb_trim(skb, len);
	return 0;
}

void *__pskb_pull_tail(struct sk_buff *skb, int delta)
{
	unsigned int length;
	unsigned char *target;
	unsigned char *source;

	if (delta <= 0 || skb->data_len == 0)
		return skb->data;
	length = (unsigned int)delta;
	if (length > skb->data_len)
		length = skb->data_len;
	target = skb->tail;
	source = skb->data + skb->len;
	memcpy(target, source, length);
	skb->data_len -= length;
	skb->len += length;
	skb->tail += length;
	return skb->data;
}

int skb_cow_head(struct sk_buff *skb, unsigned int headroom)
{
	(void)skb;
	(void)headroom;
	return 0;
}

unsigned int skb_headlen(const struct sk_buff *skb)
{
	return skb->len - skb->data_len;
}

unsigned char *skb_tail_pointer(const struct sk_buff *skb)
{
	return skb->tail;
}

struct skb_shared_info *skb_shinfo(const struct sk_buff *skb)
{
	return skb->shinfo;
}

int skb_is_gso(const struct sk_buff *skb)
{
	return skb->shinfo != NULL && skb->shinfo->gso_size != 0;
}

int skb_is_gso_v6(const struct sk_buff *skb)
{
	return skb->protocol == htons(ETH_P_IPV6) && skb_is_gso(skb);
}

unsigned int skb_tcp_all_headers(const struct sk_buff *skb)
{
	(void)skb;
	return 0;
}

void skb_fill_page_desc(struct sk_buff *skb, int i, struct page *page,
			int off, int size)
{
	if (skb->shinfo == NULL || i < 0 || i >= MAX_SKB_FRAGS)
		return;
	skb->shinfo->frags[i].page = page;
	skb->shinfo->frags[i].offset = (unsigned int)off;
	skb->shinfo->frags[i].size = (unsigned int)size;
	if (skb->shinfo->nr_frags < (unsigned int)(i + 1))
		skb->shinfo->nr_frags = (unsigned int)(i + 1);
}

int skb_checksum_none_assert(const struct sk_buff *skb)
{
	return skb->ip_summed == CHECKSUM_NONE;
}

unsigned int skb_checksum_start_offset(const struct sk_buff *skb)
{
	return skb->csum_start;
}

int skb_network_offset(const struct sk_buff *skb)
{
	(void)skb;
	return 0;
}

int skb_transport_offset(const struct sk_buff *skb)
{
	(void)skb;
	return 0;
}

int skb_vlan_tag_present(const struct sk_buff *skb)
{
	(void)skb;
	return 0;
}

u16 skb_vlan_tag_get(const struct sk_buff *skb)
{
	(void)skb;
	return 0;
}

void skb_tx_timestamp(struct sk_buff *skb)
{
	(void)skb;
}

int eth_skb_pad(struct sk_buff *skb)
{
	if (skb->len < ETH_ZLEN) {
		unsigned int pad = ETH_ZLEN - skb->len;
		unsigned char *tail = skb_put(skb, pad);
		if (tail == NULL)
			return -ENOMEM;
		memset(tail, 0, pad);
	}
	return 0;
}

void napi_free_frags(struct napi_struct *napi)
{
	(void)napi;
}

struct sk_buff *napi_get_frags(struct napi_struct *napi)
{
	(void)napi;
	return kpi_alloc_skb(2048);
}

/* ---------------------------------------------------------------------- */
/* DMA windows and bounce slots                                            */
/* ---------------------------------------------------------------------- */

void kpi_add_dma_window(int handle, unsigned char *cpu, uint64_t bus,
			uint64_t len)
{
	if (kpi_window_count >= KPI_MAX_WINDOWS)
		return;
	kpi_windows[kpi_window_count].cpu = cpu;
	kpi_windows[kpi_window_count].bus = bus;
	kpi_windows[kpi_window_count].len = len;
	kpi_windows[kpi_window_count].used = 0;
	kpi_windows[kpi_window_count].handle = handle;
	kpi_window_count++;
}

static int kpi_dma_alloc(uint64_t size, uint64_t align, unsigned char **cpu,
			 dma_addr_t *bus)
{
	int index;

	if (align == 0)
		align = 64;
	for (index = 0; index < kpi_window_count; index++) {
		struct kpi_window *window = &kpi_windows[index];
		uint64_t offset = ALIGN(window->used, align);
		if (offset + size > window->len)
			continue;
		window->used = offset + size;
		*cpu = window->cpu + offset;
		*bus = (dma_addr_t)(window->bus + offset);
		return 0;
	}
	return -ENOMEM;
}

static struct kpi_stream *kpi_stream_from_bus(dma_addr_t bus)
{
	int index;

	for (index = 0; index < kpi_stream_count; index++) {
		if (kpi_streams[index].bus == (uint64_t)bus &&
		    kpi_streams[index].in_use)
			return &kpi_streams[index];
	}
	return NULL;
}

static struct kpi_window *kpi_window_for_bus(uint64_t bus, uint64_t len)
{
	int index;

	for (index = 0; index < kpi_window_count; index++) {
		struct kpi_window *window = &kpi_windows[index];
		if (bus >= window->bus && bus <= window->bus + window->len &&
		    len <= window->bus + window->len - bus)
			return window;
	}
	return NULL;
}

/* Synchronise the slot's real cache lines before or after the device transfer. */
static void kpi_stream_sync(struct kpi_stream *stream, size_t size, int op)
{
	static int reported;

	if (stream == NULL || stream->handle < 0)
		return;
	if (size > stream->size)
		size = stream->size;
	if (kpi_host_dma_sync(stream->handle, stream->offset, size, op) < 0 &&
	    !reported) {
		reported = 1;
		kpi_log("linux-kpi: dma sync op=%d failed\n", op);
	}
}

static void kpi_stream_attach(struct kpi_stream *stream, uint64_t bus,
			      unsigned int size)
{
	struct kpi_window *window = kpi_window_for_bus(bus, size);

	stream->handle = -1;
	stream->offset = 0;
	if (window == NULL)
		return;
	stream->handle = window->handle;
	stream->offset = bus - window->bus;
}

static struct kpi_stream *kpi_stream_alloc(unsigned int size, int direction,
					   void *cpu)
{
	int index;

	for (index = 0; index < kpi_stream_count; index++) {
		struct kpi_stream *stream = &kpi_streams[index];
		if (!stream->in_use && stream->size >= size) {
			stream->in_use = 1;
			stream->direction = direction;
			stream->cpu = cpu;
			if (direction == DMA_TO_DEVICE && cpu != NULL) {
				memcpy(stream->slot, cpu, size);
				kpi_stream_sync(stream, size,
						KPI_DMA_SYNC_TO_DEVICE);
			}
			return stream;
		}
	}
	if (kpi_stream_count >= KPI_STREAM_SLOTS)
		return NULL;
	{
		struct kpi_stream *stream = &kpi_streams[kpi_stream_count];
		unsigned char *slot_cpu;
		dma_addr_t slot_bus;
		if (kpi_dma_alloc(KPI_STREAM_SIZE, 64, &slot_cpu, &slot_bus) != 0)
			return NULL;
		memset(stream, 0, sizeof(*stream));
		stream->slot = slot_cpu;
		stream->bus = (uint64_t)slot_bus;
		stream->size = KPI_STREAM_SIZE;
		stream->direction = direction;
		stream->in_use = 1;
		stream->cpu = cpu;
		kpi_stream_attach(stream, stream->bus, stream->size);
		kpi_stream_count++;
		if (direction == DMA_TO_DEVICE && cpu != NULL) {
			memcpy(stream->slot, cpu, size);
			kpi_stream_sync(stream, size, KPI_DMA_SYNC_TO_DEVICE);
		}
		return stream;
	}
}

void *dma_alloc_coherent(struct device *dev, size_t size, dma_addr_t *dma_handle,
			 gfp_t flag)
{
	unsigned char *cpu;
	(void)dev;
	(void)flag;
	if (kpi_dma_alloc(size, PAGE_SIZE, &cpu, dma_handle) != 0)
		return NULL;
	memset(cpu, 0, size);
	return cpu;
}

void dma_free_coherent(struct device *dev, size_t size, void *cpu_addr,
		       dma_addr_t dma_handle)
{
	(void)dev;
	(void)size;
	(void)cpu_addr;
	(void)dma_handle;
}

dma_addr_t dma_map_single(struct device *dev, void *ptr, size_t size,
			  int direction)
{
	struct kpi_stream *stream;
	(void)dev;
	stream = kpi_stream_alloc((unsigned int)size, direction, ptr);
	if (stream == NULL)
		return 0;
	return (dma_addr_t)stream->bus;
}

void dma_unmap_single(struct device *dev, dma_addr_t dma_addr, size_t size,
		      int direction)
{
	struct kpi_stream *stream;
	(void)dev;
	stream = kpi_stream_from_bus(dma_addr);
	if (stream == NULL)
		return;
	if (direction == DMA_FROM_DEVICE) {
		size_t copy = size;
		kpi_stream_sync(stream, size, KPI_DMA_SYNC_FROM_DEVICE);
		if (copy > stream->size)
			copy = stream->size;
		if (stream->cpu != NULL)
			memcpy(stream->cpu, stream->slot, copy);
	}
	stream->in_use = 0;
	stream->direction = 0;
	stream->cpu = NULL;
}

dma_addr_t dma_map_page(struct device *dev, struct page *page, size_t offset,
			size_t size, int direction)
{
	return dma_map_single(dev, page_address(page) + offset, size, direction);
}

void dma_unmap_page(struct device *dev, dma_addr_t dma_addr, size_t size,
		    int direction)
{
	dma_unmap_single(dev, dma_addr, size, direction);
}

void dma_sync_single_for_cpu(struct device *dev, dma_addr_t dma_addr,
			     size_t size, int direction)
{
	struct kpi_stream *stream;
	size_t copy = size;
	(void)dev;
	stream = kpi_stream_from_bus(dma_addr);
	if (stream == NULL)
		return;
	/* The device may have written the slot; invalidate before the CPU reads it. */
	kpi_stream_sync(stream, size, KPI_DMA_SYNC_FROM_DEVICE);
	if (direction != DMA_FROM_DEVICE || stream->cpu == NULL)
		return;
	if (copy > stream->size)
		copy = stream->size;
	memcpy(stream->cpu, stream->slot, copy);
}

void dma_sync_single_for_device(struct device *dev, dma_addr_t dma_addr,
				size_t size, int direction)
{
	struct kpi_stream *stream;
	(void)dev;
	(void)direction;
	stream = kpi_stream_from_bus(dma_addr);
	if (stream == NULL)
		return;
	kpi_stream_sync(stream, size, KPI_DMA_SYNC_TO_DEVICE);
}

int dma_mapping_error(struct device *dev, dma_addr_t dma_addr)
{
	(void)dev;
	return dma_addr == 0;
}

int dma_set_mask_and_coherent(struct device *dev, u64 mask)
{
	(void)dev;
	(void)mask;
	return 0;
}

int dma_set_coherent_mask(struct device *dev, u64 mask)
{
	(void)dev;
	(void)mask;
	return 0;
}

int dma_set_mask(struct device *dev, u64 mask)
{
	(void)dev;
	(void)mask;
	return 0;
}

/* ---------------------------------------------------------------------- */
/* PCI                                                                     */
/* ---------------------------------------------------------------------- */

unsigned long pci_resource_start(struct pci_dev *dev, int bar)
{
	(void)dev;
	return bar == 0 ? (unsigned long)kpi_bar : 0;
}

unsigned long pci_resource_len(struct pci_dev *dev, int bar)
{
	(void)dev;
	return bar == 0 ? kpi_bar_len : 0;
}

unsigned long pci_resource_flags(struct pci_dev *dev, int bar)
{
	(void)dev;
	(void)bar;
	return IORESOURCE_MEM;
}

int pci_enable_device(struct pci_dev *dev)
{
	(void)dev;
	return 0;
}

int pci_enable_device_mem(struct pci_dev *dev)
{
	(void)dev;
	return 0;
}

void pci_disable_device(struct pci_dev *dev)
{
	(void)dev;
}

void pci_set_master(struct pci_dev *dev)
{
	(void)dev;
}

int pci_clear_mwi(struct pci_dev *dev)
{
	(void)dev;
	return 0;
}

int pci_set_mwi(struct pci_dev *dev)
{
	(void)dev;
	return 0;
}

int pci_request_selected_regions(struct pci_dev *dev, int bars, const char *name)
{
	(void)dev;
	(void)bars;
	(void)name;
	return 0;
}

void pci_release_selected_regions(struct pci_dev *dev, int bars)
{
	(void)dev;
	(void)bars;
}

int pci_select_bars(struct pci_dev *dev, unsigned long flags)
{
	(void)dev;
	(void)flags;
	return 1;
}

int pci_read_config_word(struct pci_dev *dev, int where, u16 *val)
{
	(void)dev;
	if (kpi_config == NULL || where < 0 ||
	    (unsigned long)(where + 2) > kpi_config_len)
		return -EINVAL;
	*val = (u16)(kpi_config[where] | ((u16)kpi_config[where + 1] << 8));
	return 0;
}

int pci_write_config_word(struct pci_dev *dev, int where, u16 val)
{
	(void)dev;
	if (kpi_config == NULL || where < 0 ||
	    (unsigned long)(where + 2) > kpi_config_len)
		return -EINVAL;
	kpi_config[where] = (unsigned char)(val & 0xff);
	kpi_config[where + 1] = (unsigned char)(val >> 8);
	return 0;
}

int pci_save_state(struct pci_dev *dev)
{
	(void)dev;
	return 0;
}

int pci_set_power_state(struct pci_dev *dev, int state)
{
	(void)dev;
	(void)state;
	return 0;
}

int pci_enable_wake(struct pci_dev *dev, int state, bool enable)
{
	(void)dev;
	(void)state;
	(void)enable;
	return 0;
}

int pci_wake_from_d3(struct pci_dev *dev, bool enable)
{
	(void)dev;
	(void)enable;
	return 0;
}

int device_can_wakeup(struct device *dev)
{
	(void)dev;
	return 0;
}

void device_set_wakeup_enable(struct device *dev, bool enable)
{
	(void)dev;
	(void)enable;
}

void *pci_get_drvdata(struct pci_dev *dev)
{
	return dev->driver_data;
}

void pci_set_drvdata(struct pci_dev *dev, void *data)
{
	dev->driver_data = data;
}

const char *pci_name(const struct pci_dev *dev)
{
	(void)dev;
	return "e1000";
}

int pci_channel_offline(struct pci_dev *dev)
{
	(void)dev;
	return 0;
}

struct pci_dev *to_pci_dev(struct device *dev)
{
	return (struct pci_dev *)dev;
}

int pcix_get_mmrbc(struct pci_dev *dev)
{
	(void)dev;
	return 0;
}

void pcix_set_mmrbc(struct pci_dev *dev, int mmrbc)
{
	(void)dev;
	(void)mmrbc;
}

void *ioremap(unsigned long phys, unsigned long size)
{
	(void)size;
	if (kpi_bar != NULL && phys == (unsigned long)kpi_bar)
		return kpi_bar;
	return NULL;
}

void iounmap(void *addr)
{
	(void)addr;
}

void *pci_ioremap_bar(struct pci_dev *pdev, int bar)
{
	(void)pdev;
	(void)bar;
	return kpi_bar;
}

void *phys_to_virt(unsigned long phys)
{
	return (void *)phys;
}

unsigned long virt_to_phys(const void *addr)
{
	return (unsigned long)addr;
}

int pci_register_driver(struct pci_driver *driver)
{
	const struct pci_device_id *id;

	if (driver == NULL || driver->probe == NULL)
		return -EINVAL;
	kpi_driver = driver;
	id = driver->id_table;
	while (id != NULL && id->vendor != 0) {
		if (id->vendor == kpi_pci_dev.vendor &&
		    id->device == kpi_pci_dev.device) {
			kpi_probe_result = driver->probe(&kpi_pci_dev, id);
			return kpi_probe_result;
		}
		id++;
	}
	return -ENODEV;
}

void pci_unregister_driver(struct pci_driver *driver)
{
	if (driver != NULL && driver->remove != NULL && kpi_probe_result == 0)
		driver->remove(&kpi_pci_dev);
	kpi_driver = NULL;
}

/* ---------------------------------------------------------------------- */
/* Interrupts                                                              */
/* ---------------------------------------------------------------------- */

int request_irq(unsigned int irq, irq_handler_t handler, unsigned long flags,
		const char *name, void *dev)
{
	(void)irq;
	(void)flags;
	(void)name;
	kpi_irq_handler = handler;
	kpi_irq_dev = dev;
	return 0;
}

void free_irq(unsigned int irq, void *dev_id)
{
	(void)irq;
	(void)dev_id;
	kpi_irq_handler = NULL;
	kpi_irq_dev = NULL;
}

void enable_irq(unsigned int irq)
{
	(void)irq;
}

void disable_irq(unsigned int irq)
{
	(void)irq;
}

void disable_hardirq(unsigned int irq)
{
	(void)irq;
}

void synchronize_irq(unsigned int irq)
{
	(void)irq;
}

/* ---------------------------------------------------------------------- */
/* Network device core                                                     */
/* ---------------------------------------------------------------------- */

struct net_device *alloc_netdev(int sizeof_priv, const char *name,
				void (*setup)(struct net_device *))
{
	struct net_device *dev = calloc(1, sizeof(*dev));
	(void)name;
	(void)setup;
	if (dev == NULL)
		return NULL;
	dev->priv = calloc(1, sizeof_priv > 0 ? (size_t)sizeof_priv : 1);
	if (dev->priv == NULL) {
		free(dev);
		return NULL;
	}
	strncpy(dev->name, "eth0", IFNAMSIZ - 1);
	dev->addr_len = ETH_ALEN;
	dev->mtu = ETH_DATA_LEN;
	dev->min_mtu = 46;
	dev->max_mtu = 16110;
	dev->carrier = 0;
	INIT_LIST_HEAD(&dev->mc);
	INIT_LIST_HEAD(&dev->uc);
	return dev;
}

struct net_device *alloc_etherdev(int sizeof_priv)
{
	return alloc_netdev(sizeof_priv, "eth%d", NULL);
}

void free_netdev(struct net_device *dev)
{
	if (dev == NULL)
		return;
	free(dev->priv);
	free(dev);
}

void *netdev_priv(const struct net_device *dev)
{
	return dev->priv;
}

int register_netdev(struct net_device *dev)
{
	kpi_netdev = dev;
	dev->reg_state = 2;
	if (dev->name[0] == '\0')
		strncpy(dev->name, "eth0", IFNAMSIZ - 1);
	return 0;
}

void unregister_netdev(struct net_device *dev)
{
	(void)dev;
	kpi_netdev = NULL;
}

void netif_carrier_on(struct net_device *dev)
{
	dev->carrier = 1;
}

void netif_carrier_off(struct net_device *dev)
{
	dev->carrier = 0;
}

int netif_carrier_ok(const struct net_device *dev)
{
	return dev->carrier;
}

void netif_start_queue(struct net_device *dev)
{
	dev->queue_stopped = 0;
}

void netif_stop_queue(struct net_device *dev)
{
	dev->queue_stopped = 1;
}

void netif_wake_queue(struct net_device *dev)
{
	dev->queue_stopped = 0;
}

int netif_queue_stopped(const struct net_device *dev)
{
	return dev->queue_stopped;
}

int netif_running(const struct net_device *dev)
{
	return (dev->flags & IFF_UP) != 0;
}

void netif_tx_disable(struct net_device *dev)
{
	dev->tx_disable = 1;
}

void netif_device_attach(struct net_device *dev)
{
	(void)dev;
}

void netif_device_detach(struct net_device *dev)
{
	(void)dev;
}

struct netdev_queue *netdev_get_tx_queue(const struct net_device *dev,
					 unsigned int index)
{
	(void)index;
	return (struct netdev_queue *)&dev->tx_queue;
}

int netif_xmit_stopped(const struct netdev_queue *queue)
{
	return queue != NULL && queue->state != 0;
}

void netdev_sent_queue(struct net_device *dev, unsigned int bytes)
{
	(void)dev;
	(void)bytes;
}

void netdev_completed_queue(struct net_device *dev, unsigned int pkts,
			    unsigned int bytes)
{
	(void)dev;
	(void)pkts;
	(void)bytes;
}

void netdev_reset_queue(struct net_device *dev)
{
	(void)dev;
}

int netdev_xmit_more(void)
{
	return 0;
}

unsigned int netdev_uc_count(const struct net_device *dev)
{
	(void)dev;
	return 0;
}

void netif_napi_add(struct net_device *dev, struct napi_struct *napi,
		    int (*poll)(struct napi_struct *, int))
{
	napi->poll = poll;
	napi->weight = 64;
	napi->pending = 0;
	napi->enabled = 0;
	napi->dev = dev;
	kpi_napi = napi;
}

void netif_napi_del(struct napi_struct *napi)
{
	(void)napi;
}

void napi_enable(struct napi_struct *napi)
{
	napi->enabled = 1;
}

void napi_disable(struct napi_struct *napi)
{
	napi->enabled = 0;
	napi->pending = 0;
}

int napi_schedule_prep(struct napi_struct *napi)
{
	return napi->enabled && !napi->pending;
}

void __napi_schedule(struct napi_struct *napi)
{
	napi->pending = 1;
}

void napi_complete(struct napi_struct *napi)
{
	napi->pending = 0;
}

int napi_complete_done(struct napi_struct *napi, int work)
{
	(void)work;
	napi->pending = 0;
	return 1;
}

static void kpi_capture_skb(struct sk_buff *skb)
{
	unsigned int length;

	if (skb == NULL)
		return;
	length = skb->len;
	if (length > sizeof(kpi_rx_frame))
		length = sizeof(kpi_rx_frame);
	memcpy(kpi_rx_frame, skb->data, length);
	kpi_rx_len = length;
	kpi_rx_seen = 1;
}

int napi_gro_receive(struct napi_struct *napi, struct sk_buff *skb)
{
	(void)napi;
	kpi_capture_skb(skb);
	kfree_skb(skb);
	return 0;
}

int napi_gro_frags(struct napi_struct *napi)
{
	(void)napi;
	return 0;
}

int netif_receive_skb(struct sk_buff *skb)
{
	kpi_capture_skb(skb);
	kfree_skb(skb);
	return 0;
}

void netif_rx(struct sk_buff *skb)
{
	(void)netif_receive_skb(skb);
}

void netif_rx_ni(struct sk_buff *skb)
{
	(void)netif_receive_skb(skb);
}

int is_multicast_ether_addr(const unsigned char *addr)
{
	return addr != NULL && (addr[0] & 1) != 0;
}

int is_broadcast_ether_addr(const unsigned char *addr)
{
	int index;

	if (addr == NULL)
		return 0;
	for (index = 0; index < ETH_ALEN; index++) {
		if (addr[index] != 0xff)
			return 0;
	}
	return 1;
}

int is_valid_ether_addr(const unsigned char *addr)
{
	int index;
	int all_zero = 1;

	if (addr == NULL)
		return 0;
	for (index = 0; index < ETH_ALEN; index++) {
		if (addr[index] != 0)
			all_zero = 0;
	}
	return !all_zero && !is_multicast_ether_addr(addr);
}

void eth_hw_addr_set(struct net_device *dev, const unsigned char *addr)
{
	memcpy(dev->dev_addr, addr, ETH_ALEN);
}

__be16 eth_type_trans(struct sk_buff *skb, struct net_device *dev)
{
	struct ethhdr *eth;

	(void)dev;
	if (skb->len < ETH_HLEN)
		return 0;
	eth = (struct ethhdr *)skb->data;
	skb_pull(skb, ETH_HLEN);
	return eth->h_proto;
}

int eth_validate_addr(struct net_device *dev)
{
	return is_valid_ether_addr(dev->dev_addr) ? 0 : -EADDRNOTAVAIL;
}

/* ---------------------------------------------------------------------- */
/* ethtool helpers                                                         */
/* ---------------------------------------------------------------------- */

void ethtool_convert_legacy_u32_to_link_mode(unsigned long *mask, u32 legacy)
{
	int bit = 0;
	linkmode_zero(mask);
	while (bit < 32) {
		if (legacy & (1u << bit))
			linkmode_set_bit(bit, mask);
		bit++;
	}
}

void ethtool_convert_link_mode_to_legacy_u32(u32 *legacy,
					     const unsigned long *mask)
{
	u32 value = 0;
	int bit;

	for (bit = 0; bit < 32; bit++) {
		if (linkmode_test_bit(bit, mask))
			value |= 1u << bit;
	}
	if (legacy != NULL)
		*legacy = value;
}

int ethtool_op_get_ts_info(struct net_device *dev, struct ethtool_ts_info *info)
{
	(void)dev;
	if (info != NULL)
		info->so_timestamping = 0;
	return 0;
}

/* ---------------------------------------------------------------------- */
/* Driver invocation                                                       */
/* ---------------------------------------------------------------------- */

void kpi_set_resources(unsigned long bar_base, unsigned long bar_len,
		       unsigned long config_base, unsigned long config_len,
		       int irq_handle, int irq_line)
{
	kpi_bar = (unsigned char *)bar_base;
	kpi_bar_len = bar_len;
	kpi_config = (unsigned char *)config_base;
	kpi_config_len = config_len;
	kpi_irq_handle = irq_handle;
	kpi_irq_line = (unsigned int)irq_line;
}

static void kpi_poll_napi(void)
{
	if (kpi_napi != NULL && kpi_napi->pending && kpi_napi->poll != NULL)
		(void)kpi_napi->poll(kpi_napi, kpi_napi->weight);
}

static void kpi_wait_irq(void)
{
	long count;

	if (kpi_irq_handle < 0)
		return;
	count = raven_syscall2(RAVEN_IRQ_WAIT, kpi_irq_handle, 1000000);
	if (count > 0) {
		(void)raven_syscall1(RAVEN_IRQ_ACK, kpi_irq_handle);
		if (kpi_irq_handler != NULL)
			(void)kpi_irq_handler((int)kpi_irq_line, kpi_irq_dev);
	}
}

static struct sk_buff *kpi_build_arp(void)
{
	struct sk_buff *skb;
	unsigned char *frame;
	unsigned char *mac;

	if (kpi_netdev == NULL)
		return NULL;
	skb = kpi_alloc_skb(64);
	if (skb == NULL)
		return NULL;
	frame = skb_put(skb, KPI_ARP_LEN);
	mac = kpi_netdev->dev_addr;
	memset(frame, 0xff, 6);
	memcpy(frame + 6, mac, 6);
	frame[12] = 0x08;
	frame[13] = 0x06;
	frame[14] = 0x00;
	frame[15] = 0x01;
	frame[16] = 0x08;
	frame[17] = 0x00;
	frame[18] = 0x06;
	frame[19] = 0x04;
	frame[20] = 0x00;
	frame[21] = 0x01;
	memcpy(frame + 22, mac, 6);
	frame[28] = 10;
	frame[29] = 0;
	frame[30] = 2;
	frame[31] = 15;
	memset(frame + 32, 0, 6);
	frame[38] = 10;
	frame[39] = 0;
	frame[40] = 2;
	frame[41] = 2;
	skb->protocol = htons(ETH_P_ARP);
	return skb;
}

int kpi_run_driver(void)
{
	struct sk_buff *skb;
	int loop;
	int close_result;

	memset(&kpi_pci_dev, 0, sizeof(kpi_pci_dev));
	kpi_pci_dev.vendor = PCI_VENDOR_ID_INTEL;
	kpi_pci_dev.device = PCI_DEVICE_ID_INTEL_E1000;
	kpi_pci_dev.revision = kpi_config != NULL ? kpi_config[8] : 0;
	kpi_pci_dev.irq = kpi_irq_line;
	if (kpi_config != NULL && kpi_config_len > 0x2f) {
		kpi_pci_dev.subsystem_vendor =
			(u16)(kpi_config[0x2c] | (kpi_config[0x2d] << 8));
		kpi_pci_dev.subsystem_device =
			(u16)(kpi_config[0x2e] | (kpi_config[0x2f] << 8));
	}
	if (kpi_module_init_fn == NULL) {
		printk("linux-kpi: driver has no module init\n");
		return 1;
	}
	kpi_module_init_fn();
	if (kpi_probe_result != 0 || kpi_netdev == NULL) {
		printk("linux-kpi: probe failed %d\n", kpi_probe_result);
		return 1;
	}
	printk("linux-kpi: probe ok mac=%02x:%02x:%02x:%02x:%02x:%02x\n",
	       kpi_netdev->dev_addr[0], kpi_netdev->dev_addr[1],
	       kpi_netdev->dev_addr[2], kpi_netdev->dev_addr[3],
	       kpi_netdev->dev_addr[4], kpi_netdev->dev_addr[5]);
	if (kpi_netdev->netdev_ops == NULL ||
	    kpi_netdev->netdev_ops->ndo_open == NULL) {
		printk("linux-kpi: netdev has no open\n");
		return 1;
	}
	kpi_probe_result = kpi_netdev->netdev_ops->ndo_open(kpi_netdev);
	if (kpi_probe_result != 0) {
		printk("linux-kpi: open failed %d\n", kpi_probe_result);
		return 1;
	}
	kpi_netdev->flags |= IFF_UP;
	printk("linux-kpi: open ok\n");
	for (loop = 0; loop < 3000; loop++) {
		if ((*(volatile u32 *)(kpi_bar + 0x8) & 0x2) != 0)
			break;
		kpi_run_work();
		kpi_wait_irq();
		kpi_poll_napi();
		jiffies++;
	}
	printk("linux-kpi: link status=0x%x loops=%d\n",
	       *(volatile u32 *)(kpi_bar + 0x8), loop);
	for (loop = 0; loop < 8 && !kpi_rx_seen; loop++) {
		int inner;

		skb = kpi_build_arp();
		if (skb == NULL) {
			printk("linux-kpi: skb allocation failed\n");
			return 1;
		}
		if (kpi_netdev->netdev_ops->ndo_start_xmit(skb, kpi_netdev) !=
		    NETDEV_TX_OK) {
			printk("linux-kpi: xmit failed\n");
			return 1;
		}
		kpi_tx_seen = 1;
		printk("linux-kpi: tx frame %u bytes\n", skb->len);
		for (inner = 0; inner < 400 && !kpi_rx_seen; inner++) {
			kpi_run_work();
			kpi_wait_irq();
			kpi_poll_napi();
			jiffies++;
		}
	}
	if (!kpi_rx_seen) {
		printk("linux-kpi: no rx frame\n");
		return 1;
	}
	printk("linux-kpi: rx frame %u bytes\n", kpi_rx_len);
	close_result = 0;
	if (kpi_netdev->netdev_ops->ndo_stop != NULL)
		close_result = kpi_netdev->netdev_ops->ndo_stop(kpi_netdev);
	if (close_result != 0)
		printk("linux-kpi: close result %d\n", close_result);
	if (kpi_module_exit_fn != NULL)
		kpi_module_exit_fn();
	printk("linux-kpi: done\n");
	return 0;
}

int kpi_tx_rx_result(void)
{
	return kpi_tx_seen && kpi_rx_seen;
}
