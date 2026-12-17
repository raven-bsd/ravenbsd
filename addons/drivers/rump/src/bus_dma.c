/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * NetBSD bus_dma(9) implementation for the rump host.
 *
 * The host receives exactly one device-visible DMA window from devd
 * (DMA_ALLOC).  bus_dmamem_alloc() carves driver DMA memory from the bottom
 * of that window and the packet-cluster pool grows from the top; a caller
 * that would cross the other region fails with ENOMEM instead of silently
 * over-allocating or bouncing.  bus_dmamap_load() accepts only buffers that
 * live in the window and translates them to the bus address DMA_INFO
 * reported; every sync is a raw DMA_SYNC (0x77) with the ticket's direction
 * mapping and a trace line the qtest asserts.
 */

#include <rump_kpi.h>
#include <sys/bus.h>
#include <sys/mbuf.h>

#define RUMP_DMA_MAX_BLOCKS 64

struct dma_block {
	bus_size_t offset;
	bus_size_t size;
	int used;
};

struct rump_bus_dma_tag {
	bus_size_t alignment;
	bus_addr_t boundary;
	bus_addr_t lowaddr;
	bus_addr_t highaddr;
	bus_size_t maxsize;
	bus_size_t maxsegsz;
	int nsegments;
};

static struct {
	int configured;
	int handle;
	void *va;
	bus_size_t size;
	uint64_t bus;
	struct dma_block blocks[RUMP_DMA_MAX_BLOCKS];
	int nblocks;
	uint8_t *cluster_used;
	int clusters;
} window;

void
rump_host_dma_configure(int handle, void *va, bus_size_t size, uint64_t bus)
{
	KASSERT(size != 0 && size <= 16 * 1024 * 1024);
	KASSERT(size % MCLBYTES == 0);
	KASSERT(bus <= UINT64_MAX - size);
	KASSERT(!window.configured);
	window.clusters = (int)(size / MCLBYTES);
	window.cluster_used = kmem_zalloc(window.clusters, KM_SLEEP);
	if (window.cluster_used == NULL)
		panic("DMA cluster bookkeeping allocation failed");
	window.configured = 1;
	window.handle = handle;
	window.va = va;
	window.size = size;
	window.bus = bus;
	window.nblocks = 0;
}

int
rump_host_dma_ready(void)
{
	return window.configured;
}

/*
 * Lowest busy cluster offset, so driver DMA memory never grows into a live
 * packet buffer.
 */
static bus_size_t
cluster_floor(void)
{
	int i;

	for (i = window.clusters - 1; i >= 0; i--) {
		if (window.cluster_used[i] != 0)
			return window.size - (bus_size_t)(i + 1) * MCLBYTES;
	}
	return window.size;
}

/*
 * Highest end of a live driver DMA block.  Packet clusters grow down from
 * the top of the window and must stop before they reach driver memory.
 */
static bus_size_t
mem_ceiling(void)
{
	bus_size_t top = 0;
	int i;

	for (i = 0; i < window.nblocks; i++) {
		bus_size_t end;

		if (window.blocks[i].used == 0)
			continue;
		end = window.blocks[i].offset + window.blocks[i].size;
		if (end > top)
			top = end;
	}
	return top;
}

void *
rump_dma_cluster_alloc(void)
{
	bus_size_t ceiling;
	int i;

	if (!window.configured)
		return NULL;
	ceiling = mem_ceiling();
	for (i = 0; i < window.clusters; i++) {
		bus_size_t offset;

		if (window.cluster_used[i] != 0)
			continue;
		offset = window.size - (bus_size_t)(i + 1) * MCLBYTES;
		if (offset < ceiling)
			continue;
		window.cluster_used[i] = 1;
		return (void *)((uintptr_t)window.va + offset);
	}
	return NULL;
}

int
rump_dma_reserve_tx(unsigned int count)
{
	unsigned int free_count = 0;
	bus_size_t ceiling = mem_ceiling();
	for (int i = 0; i < window.clusters; i++)
		if (!window.cluster_used[i] &&
		    window.size - (bus_size_t)(i + 1) * MCLBYTES >= ceiling)
			free_count++;
	if (free_count < count)
		return ENOMEM;
	for (int i = 0; i < window.clusters && count; i++) {
		if (!window.cluster_used[i] &&
		    window.size - (bus_size_t)(i + 1) * MCLBYTES >= ceiling) {
			window.cluster_used[i] = 2; /* reserved, available to TX */
			count--;
		}
	}
	return 0;
}

void *
rump_dma_tx_cluster_alloc(void)
{
	for (int i = 0; i < window.clusters; i++) {
		if (window.cluster_used[i] == 2) {
			window.cluster_used[i] = 3; /* reserved, in flight */
			return (uint8_t *)window.va + window.size -
			    (bus_size_t)(i + 1) * MCLBYTES;
		}
	}
	return NULL;
}

void
rump_dma_cluster_free(void *pointer)
{
	uintptr_t address = (uintptr_t)pointer;
	uintptr_t base = (uintptr_t)window.va;
	bus_size_t offset;
	int index;

	if (!window.configured || address < base || address >= base + window.size)
		return;
	offset = address - base;
	if (offset % MCLBYTES != 0)
		return;
	index = (int)((window.size - offset) / MCLBYTES) - 1;
	if (index >= 0 && index < window.clusters)
		window.cluster_used[index] = window.cluster_used[index] == 3 ? 2 : 0;
}

int
rump_dma_in_window(const void *pointer, bus_size_t length, uint64_t *bus)
{
	uintptr_t address = (uintptr_t)pointer;
	uintptr_t base = (uintptr_t)window.va;

	if (!window.configured)
		return 0;
	if (address < base || address - base > window.size)
		return 0;
	if (length > window.size - (address - base))
		return 0;
	if (bus != NULL)
		*bus = window.bus + (address - base);
	return 1;
}

int
bus_dma_tag_create(bus_dma_tag_t parent, bus_size_t alignment,
    bus_addr_t boundary, bus_addr_t lowaddr, bus_addr_t highaddr,
    bus_dma_filter_t *filtfunc, void *filtfuncarg, bus_size_t maxsize,
    int nsegments, bus_size_t maxsegsz, int flags, bus_dma_lock_t *lockfunc,
    void *lockfuncarg, bus_dma_tag_t *dmat)
{
	bus_dma_tag_t tag;

	(void)filtfunc;
	(void)filtfuncarg;
	(void)flags;
	(void)lockfunc;
	(void)lockfuncarg;
	if (!window.configured || dmat == NULL)
		return ENXIO;
	if (nsegments <= 0 || maxsize == 0 || maxsegsz == 0)
		return EINVAL;
	tag = kmem_zalloc(sizeof(*tag), KM_SLEEP);
	if (tag == NULL)
		return ENOMEM;
	tag->alignment = alignment;
	tag->boundary = boundary;
	tag->lowaddr = lowaddr;
	tag->highaddr = highaddr;
	tag->maxsize = maxsize > window.size ? window.size : maxsize;
	tag->maxsegsz = maxsegsz > tag->maxsize ? tag->maxsize : maxsegsz;
	tag->nsegments = nsegments;
	if (parent != NULL && parent->alignment > tag->alignment)
		tag->alignment = parent->alignment;
	*dmat = tag;
	return 0;
}

int
bus_dma_tag_destroy(bus_dma_tag_t dmat)
{
	if (dmat == NULL)
		return 0;
	kmem_free(dmat, sizeof(*dmat));
	return 0;
}

int
bus_dmamap_create(bus_dma_tag_t tag, bus_size_t size, int nsegments,
    bus_size_t maxsegsz, bus_size_t boundary, int flags, bus_dmamap_t *mapp)
{
	bus_dmamap_t map;

	(void)boundary;
	(void)flags;
	if (tag == NULL || mapp == NULL || nsegments <= 0)
		return EINVAL;
	if (size > tag->maxsize)
		return EINVAL;
	map = kmem_zalloc(sizeof(*map), KM_SLEEP);
	if (map == NULL)
		return ENOMEM;
	map->dm_segs = kmem_zalloc(sizeof(*map->dm_segs) * (size_t)nsegments, KM_SLEEP);
	if (map->dm_segs == NULL) {
		kmem_free(map, sizeof(*map));
		return ENOMEM;
	}
	map->tag = tag;
	map->dm_maxnsegs = nsegments;
	map->dm_size = size;
	map->dm_maxsegsz = maxsegsz == 0 || maxsegsz > size ? size : maxsegsz;
	*mapp = map;
	return 0;
}

void
bus_dmamap_destroy(bus_dma_tag_t tag, bus_dmamap_t map)
{
	(void)tag;
	if (map == NULL)
		return;
	kmem_free(map->dm_segs, sizeof(*map->dm_segs) * (size_t)map->dm_maxnsegs);
	kmem_free(map, sizeof(*map));
}

static int
map_add_segment(bus_dmamap_t map, uint64_t bus, bus_size_t length)
{
	if (map->dm_nsegs >= map->dm_maxnsegs)
		return E2BIG;
	map->dm_segs[map->dm_nsegs].ds_addr = bus;
	map->dm_segs[map->dm_nsegs].ds_len = length;
	map->dm_nsegs++;
	map->dm_mapsize += length;
	return 0;
}

/*
 * Load one contiguous range, splitting only at the tag's maximum segment
 * size and a power-of-two boundary a segment may not cross.
 */
static int
load_range(bus_dma_tag_t tag, bus_dmamap_t map, void *buf, bus_size_t length)
{
	uint64_t bus;
	bus_size_t done = 0;

	if (length == 0)
		return 0;
	if (!rump_dma_in_window(buf, length, &bus))
		return EFAULT;
	if (tag->lowaddr != 0 && bus < tag->lowaddr)
		return EINVAL;
	if (tag->highaddr != 0 && tag->highaddr != BUS_SPACE_MAXADDR &&
	    bus + length - 1 > tag->highaddr)
		return EINVAL;
	while (done < length) {
		bus_size_t chunk = length - done;
		uint64_t address = bus + done;
		int error;

		if (chunk > map->dm_maxsegsz)
			chunk = map->dm_maxsegsz;
		if (tag->boundary != 0) {
			bus_size_t room = tag->boundary -
			    (bus_size_t)(address & (tag->boundary - 1));
			if (chunk > room)
				chunk = room;
		}
		error = map_add_segment(map, address, chunk);
		if (error != 0)
			return error;
		done += chunk;
	}
	return 0;
}

int
bus_dmamap_load(bus_dma_tag_t tag, bus_dmamap_t map, void *buf,
    bus_size_t buflen, struct proc *p, int flags)
{
	int error;

	(void)flags;
	map->dm_nsegs = 0;
	map->dm_mapsize = 0;
	if (p != NULL || buflen > map->dm_size)
		return EINVAL;
	error = load_range(tag, map, buf, buflen);
	if (error != 0) {
		map->dm_nsegs = 0;
		map->dm_mapsize = 0;
	}
	return error;
}

int
bus_dmamap_load_mbuf(bus_dma_tag_t tag, bus_dmamap_t map, struct mbuf *m0,
    int flags)
{
	struct mbuf *m;
	int error = 0;

	(void)flags;
	map->dm_nsegs = 0;
	map->dm_mapsize = 0;
	if (m0 == NULL || (m0->m_flags & M_PKTHDR) == 0 ||
	    (bus_size_t)m0->m_pkthdr.len > map->dm_size)
		return EINVAL;
	for (m = m0; m != NULL; m = m->m_next) {
		if (m->m_len == 0)
			continue;
		error = load_range(tag, map, m->m_data, (bus_size_t)m->m_len);
		if (error != 0)
			break;
	}
	if (error != 0) {
		map->dm_nsegs = 0;
		map->dm_mapsize = 0;
	}
	return error;
}

void
bus_dmamap_unload(bus_dma_tag_t tag, bus_dmamap_t map)
{
	(void)tag;
	if (map == NULL)
		return;
	map->dm_nsegs = 0;
	map->dm_mapsize = 0;
}

static int
sync_segment(uint64_t ds_addr, bus_size_t seg_len, bus_size_t skip,
    bus_size_t length, int op)
{
	bus_size_t window_offset;

	if (skip >= seg_len)
		return 0;
	if (length > seg_len - skip)
		length = seg_len - skip;
	window_offset = (bus_size_t)(ds_addr - window.bus) + skip;
	if (rump_host_dma_sync(window.handle, window_offset, length, op) != 0)
		return EIO;
	return 0;
}

void
bus_dmamap_sync(bus_dma_tag_t tag, bus_dmamap_t map, bus_addr_t offset,
    bus_size_t len, int ops)
{
	bus_size_t start, end, done;
	int op, i;
	const char *name;

	(void)tag;
	if (map == NULL || map->dm_nsegs == 0 || len == 0)
		return;
	end = (bus_size_t)offset + len;
	if (end < (bus_size_t)offset)
		return;
	{
		int need_to = (ops & BUS_DMASYNC_PREWRITE) != 0;
		int need_from = (ops & BUS_DMASYNC_POSTREAD) != 0;
		int bidi = (ops & (BUS_DMASYNC_PREREAD |
		    BUS_DMASYNC_POSTWRITE)) != 0 || (need_to && need_from);

		if (bidi)
			op = 3;
		else if (need_to)
			op = 1;
		else if (need_from)
			op = 2;
		else
			return;
	}
	name = op == 1 ? "to-device" :
	    op == 2 ? "from-device" : "bidirectional";
	start = 0;
	for (i = 0; i < map->dm_nsegs; i++) {
		bus_size_t seg_start = start;
		bus_size_t seg_end = start + map->dm_segs[i].ds_len;
		bus_size_t local_start, local_len;

		start = seg_end;
		if (seg_end <= (bus_size_t)offset || seg_start >= end)
			continue;
		done = (bus_size_t)offset > seg_start ?
		    (bus_size_t)offset - seg_start : 0;
		local_start = seg_start + done;
		local_len = (end < seg_end ? end : seg_end) - local_start;
		if (local_len == 0)
			continue;
		(void)sync_segment(map->dm_segs[i].ds_addr,
		    map->dm_segs[i].ds_len, done, local_len, op);
		if (rump_host_trace)
			rump_host_printf("rump-vioif: dma sync handle=%d "
			    "offset=0x%lx len=%lu op=%s\n", window.handle,
			    (unsigned long)(map->dm_segs[i].ds_addr - window.bus + done),
			    (unsigned long)local_len, name);
	}
}

static bus_size_t
find_free_block(bus_size_t size, bus_size_t alignment, bus_size_t boundary)
{
	bus_size_t offset = 0;
	int i, changed;

	for (;;) {
		bus_size_t next = offset;

		offset = (offset + alignment - 1) & ~(alignment - 1);
		next = offset;
		for (i = 0; i < window.nblocks; i++) {
			bus_size_t start = window.blocks[i].offset;
			bus_size_t end = start + window.blocks[i].size;

			if (window.blocks[i].used == 0)
				continue;
			if (offset < end && start < offset + size) {
				if (end > next)
					next = end;
			}
		}
		changed = next != offset;
		offset = next;
		if (!changed)
			break;
	}
	if (boundary != 0) {
		bus_size_t room = boundary -
		    (bus_size_t)(offset & (boundary - 1));
		if (size > room)
			offset += room;
	}
	return offset;
}

int
bus_dmamem_alloc(bus_dma_tag_t tag, bus_size_t size, bus_size_t alignment,
    bus_size_t boundary, bus_dma_segment_t *segs, int nsegs, int *rsegs,
    int flags)
{
	bus_size_t offset, limit;
	int i;

	(void)flags;
	if (!window.configured || segs == NULL || nsegs < 1 || rsegs == NULL)
		return EINVAL;
	if (size == 0 || size > window.size)
		return ENOMEM;
	if (alignment == 0)
		alignment = 1;
	if ((alignment & (alignment - 1)) != 0)
		return EINVAL;
	offset = find_free_block(size, alignment, boundary);
	limit = cluster_floor();
	if (offset > limit || size > limit - offset)
		return ENOMEM;
	for (i = 0; i < window.nblocks; i++) {
		if (window.blocks[i].used == 0 &&
		    window.blocks[i].offset == offset &&
		    window.blocks[i].size >= size)
			break;
	}
	if (i == window.nblocks) {
		if (window.nblocks >= RUMP_DMA_MAX_BLOCKS)
			return ENOMEM;
		window.blocks[window.nblocks].offset = offset;
		window.blocks[window.nblocks].size = size;
		window.nblocks++;
	} else {
		window.blocks[i].size = size;
	}
	window.blocks[i].used = 1;
	segs[0].ds_addr = window.bus + offset;
	segs[0].ds_len = size;
	*rsegs = 1;
	return 0;
}

void
bus_dmamem_free(bus_dma_tag_t tag, bus_dma_segment_t *segs, int nsegs)
{
	bus_size_t offset;
	int i;

	(void)tag;
	if (segs == NULL || nsegs < 1 || !window.configured)
		return;
	offset = (bus_size_t)(segs[0].ds_addr - window.bus);
	for (i = 0; i < window.nblocks; i++) {
		if (window.blocks[i].offset == offset &&
		    window.blocks[i].used != 0) {
			window.blocks[i].used = 0;
			return;
		}
	}
}

int
bus_dmamem_map(bus_dma_tag_t tag, bus_dma_segment_t *segs, int nsegs,
    size_t size, void **vaddrp, int flags)
{
	(void)tag;
	(void)flags;
	if (segs == NULL || nsegs < 1 || vaddrp == NULL)
		return EINVAL;
	if (size > segs[0].ds_len)
		return EINVAL;
	*vaddrp = (void *)((uintptr_t)window.va +
	    (uintptr_t)(segs[0].ds_addr - window.bus));
	return 0;
}

void
bus_dmamem_unmap(bus_dma_tag_t tag, void *vaddr, size_t size)
{
	(void)tag;
	(void)vaddr;
	(void)size;
}

/*
 * Exercise the two tag promises the driver depends on: an allocation larger
 * than the window must fail, a mapping outside the window must fail, and a
 * range crossing the tag boundary with one segment must fail.  The host prints
 * the three results so the qtest asserts them.
 */
int
rump_bus_dma_selftest(void *tag_pointer)
{
	bus_dma_tag_t tag = tag_pointer;
	bus_dma_tag_t boundary_tag = NULL;
	bus_dmamap_t map = NULL;
	bus_dma_segment_t segment;
	int rsegs = 0;
	int oversized, outside, segments, error;

	oversized = bus_dmamem_alloc(tag, window.size + 4096, 0, 0, &segment,
	    1, &rsegs, 0);
	error = bus_dmamap_create(tag, 64, 1, 64, 0, 0, &map);
	if (error != 0) {
		rump_host_printf("rump-vioif: dma selftest map failed=%d\n",
		    error);
		return 1;
	}
	outside = bus_dmamap_load(tag, map, (void *)(uintptr_t)0x1000, 16,
	    NULL, 0);
	bus_dmamap_destroy(tag, map);
	map = NULL;
	error = bus_dma_tag_create(NULL, 0, 4096, 0, BUS_SPACE_MAXADDR,
	    NULL, NULL, 4096, 1, 4096, 0, NULL, NULL, &boundary_tag);
	if (error == 0)
		error = bus_dmamap_create(boundary_tag, 4096, 1, 4096, 0, 0,
		    &map);
	if (error != 0)
		segments = error;
	else {
		segments = bus_dmamap_load(boundary_tag, map,
		    (uint8_t *)window.va + 2048, 4096, NULL, 0);
		bus_dmamap_destroy(boundary_tag, map);
	}
	rump_host_printf("rump-vioif: dma selftest oversized=%s outside=%s "
	    "segments=%s\n",
	    oversized == ENOMEM ? "ENOMEM" : "wrong",
	    outside == EFAULT ? "EFAULT" : "wrong",
	    segments == E2BIG ? "E2BIG" : "wrong");
	if (boundary_tag != NULL)
		bus_dma_tag_destroy(boundary_tag);
	return oversized == ENOMEM && outside == EFAULT && segments == E2BIG ?
	    0 : 1;
}
