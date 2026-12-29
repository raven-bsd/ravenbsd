/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * NetBSD DMA mapping surface for the rump host.  The host owns the one DMA
 * window devd granted the driver (DMA_ALLOC), so every bus address is an
 * offset inside that window and every map is a window segment.  A buffer
 * outside the window cannot be made device-visible and the load fails; the
 * host never silently over-allocates or bounces it.
 */

#ifndef _RUMP_SYS_BUS_H_
#define _RUMP_SYS_BUS_H_

#ifdef RAVEN_NETBSD_AUDIO
#include <sys/types.h>
typedef size_t bus_size_t;
typedef uint64_t bus_addr_t;
typedef struct bus_space_tag *bus_space_tag_t;
typedef uintptr_t bus_space_handle_t;
#else
#include <rump_kpi.h>
#include <sys/mutex.h>
#include <sys/intr.h>
#endif

typedef struct bus_dma_segment {
	bus_addr_t ds_addr;
	bus_size_t ds_len;
} bus_dma_segment_t;

typedef struct rump_bus_dma_tag *bus_dma_tag_t;

typedef struct rump_bus_dmamap {
	struct rump_bus_dma_tag *tag;
	bus_dma_segment_t *dm_segs;
	int dm_nsegs;
	int dm_maxnsegs;
	bus_size_t dm_size;
	bus_size_t dm_maxsegsz;
	bus_size_t dm_mapsize;
} *bus_dmamap_t;

typedef void bus_dmamap_callback_t(void *, bus_dma_segment_t *, int, int);
typedef void bus_dma_filter_t(void *, bus_addr_t);
typedef int bus_dma_lock_t(void *, int);
typedef int bus_dma_segment_t_count;

#ifdef RAVEN_NETBSD_AUDIO
#include <sys/bus_proto.h>
#else
#define BUS_DMA_WAITOK		0x000
#define BUS_DMA_NOWAIT		0x001
#define BUS_DMA_ALLOCNOW	0x002
#define BUS_DMA_COHERENT		0x004
#define BUS_DMA_BUS1		0x010
#define BUS_DMA_READ		0x100
#define BUS_DMA_WRITE		0x200
#define BUS_DMA_NOCACHE		0x400
#define BUS_DMA_PREFETCHABLE	0x800

#define BUS_DMASYNC_PREREAD	0x01
#define BUS_DMASYNC_POSTREAD	0x02
#define BUS_DMASYNC_PREWRITE	0x04
#define BUS_DMASYNC_POSTWRITE	0x08
#endif

#define BUS_SPACE_MAXADDR	0xffffffffffffffffULL

struct proc;
struct mbuf;

int bus_dma_tag_create(bus_dma_tag_t parent, bus_size_t alignment,
    bus_addr_t boundary, bus_addr_t lowaddr, bus_addr_t highaddr,
    bus_dma_filter_t *filtfunc, void *filtfuncarg, bus_size_t maxsize,
    int nsegments, bus_size_t maxsegsz, int flags, bus_dma_lock_t *lockfunc,
    void *lockfuncarg, bus_dma_tag_t *dmat);
int bus_dma_tag_destroy(bus_dma_tag_t dmat);

int bus_dmamap_create(bus_dma_tag_t tag, bus_size_t size, int nsegments,
    bus_size_t maxsegsz, bus_size_t boundary, int flags,
    bus_dmamap_t *mapp);
void bus_dmamap_destroy(bus_dma_tag_t tag, bus_dmamap_t map);
int bus_dmamap_load(bus_dma_tag_t tag, bus_dmamap_t map, void *buf,
    bus_size_t buflen, struct proc *p, int flags);
int bus_dmamap_load_mbuf(bus_dma_tag_t tag, bus_dmamap_t map,
    struct mbuf *m0, int flags);
void bus_dmamap_unload(bus_dma_tag_t tag, bus_dmamap_t map);
void bus_dmamap_sync(bus_dma_tag_t tag, bus_dmamap_t map, bus_addr_t offset,
    bus_size_t len, int ops);

int bus_dmamem_alloc(bus_dma_tag_t tag, bus_size_t size, bus_size_t alignment,
    bus_size_t boundary, bus_dma_segment_t *segs, int nsegs, int *rsegs,
    int flags);
void bus_dmamem_free(bus_dma_tag_t tag, bus_dma_segment_t *segs, int nsegs);
int bus_dmamem_map(bus_dma_tag_t tag, bus_dma_segment_t *segs, int nsegs,
    size_t size, void **vaddrp, int flags);
void bus_dmamem_unmap(bus_dma_tag_t tag, void *vaddr, size_t size);

#endif /* _RUMP_SYS_BUS_H_ */
