/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/kmem.h>

/* FreeBSD's kmem_free accepts a size hint of zero. Retain the actual layout
 * in a prefix that leaves the returned pointer aligned for ordinary C types. */
struct kmem_allocation {
	_Alignas(max_align_t) size_t size;
};

struct kmem_cache {
	size_t size;
	size_t alignment;
	int (*constructor)(void *, void *, int);
	void (*destructor)(void *, void *);
	void *context;
};

static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_kmem_init(const struct raven_module_api_v1 *api)
{
	if (kernel_api != NULL)
		return EBUSY;
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, allocation_failed) +
	    sizeof(api->allocation_failed))
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

void
raven_dtrace_kmem_fini(void)
{
	kernel_api = NULL;
}

uint64_t
raven_dtrace_buffer_limit(int fraction)
{
	if (fraction <= 0 ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, managed_memory_bytes) +
	    sizeof(kernel_api->managed_memory_bytes))
		return 0;
	uint32_t cpus = kernel_api->online_cpus();
	if (cpus == 0)
		return 0;
	return kernel_api->managed_memory_bytes() / (uint64_t)fraction / cpus;
}

static _Noreturn void
allocation_failed(size_t size, size_t alignment)
{
	kernel_api->allocation_failed(size, alignment);
	__builtin_unreachable();
}

static void *
allocate(size_t size, size_t alignment, int flags)
{
	if (flags == KM_NOSLEEP)
		return kernel_api->allocate_nosleep(size, alignment);
	if (flags != KM_SLEEP)
		return NULL;
	void *address = kernel_api->allocate(size, alignment);
	if (address == NULL)
		allocation_failed(size, alignment);
	return address;
}

void *
kmem_alloc(size_t size, int flags)
{
	const size_t alignment = _Alignof(struct kmem_allocation);
	/* The donor allocates a real object even for a request of zero bytes. */
	if (size < 16)
		size = 16;
	if (size > SIZE_MAX - sizeof(struct kmem_allocation)) {
		if (flags == KM_SLEEP)
			allocation_failed(size, alignment);
		return NULL;
	}
	size += sizeof(struct kmem_allocation);
	struct kmem_allocation *block = allocate(size, alignment, flags);
	if (block == NULL)
		return NULL;
	block->size = size;
	return block + 1;
}

void
kmem_free(void *address, size_t size_hint)
{
	(void)size_hint;
	if (address == NULL)
		return;
	struct kmem_allocation *block = (struct kmem_allocation *)address - 1;
	kernel_api->release(block, block->size, _Alignof(struct kmem_allocation));
}

kmem_cache_t *
kmem_cache_create(const char *name, size_t size, size_t alignment,
    int (*constructor)(void *, void *, int), void (*destructor)(void *, void *),
    void (*reclaim)(void *), void *context, vmem_t *arena, int flags)
{
	(void)name;
	(void)reclaim; /* The FreeBSD SPL does not use this callback. */
	if (alignment == 0)
		alignment = _Alignof(max_align_t);
	if (size == 0 || (alignment & (alignment - 1)) != 0 ||
	    size > (size_t)PTRDIFF_MAX - (alignment - 1) ||
	    arena != NULL || flags != 0)
		return NULL;

	/* Object storage uses Raven's existing size classes and arena. */
	kmem_cache_t *cache = kmem_alloc(sizeof(*cache), KM_SLEEP);
	*cache = (kmem_cache_t) { size, alignment, constructor, destructor, context };
	return cache;
}

void
kmem_cache_destroy(kmem_cache_t *cache)
{
	kmem_free(cache, sizeof(*cache));
}

void *
kmem_cache_alloc(kmem_cache_t *cache, int flags)
{
	void *object = allocate(cache->size, cache->alignment, flags);
	if (object != NULL && cache->constructor != NULL &&
	    cache->constructor(object, cache->context, flags) != 0) {
		kernel_api->release(object, cache->size, cache->alignment);
		return NULL;
	}
	return object;
}

void
kmem_cache_free(kmem_cache_t *cache, void *object)
{
	if (object == NULL)
		return;
	if (cache->destructor != NULL)
		cache->destructor(object, cache->context);
	kernel_api->release(object, cache->size, cache->alignment);
}
