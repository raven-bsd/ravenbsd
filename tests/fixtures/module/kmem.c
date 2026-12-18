/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/kmem.h>

static const struct raven_module_api_v1 *kernel;
static struct raven_module_api_v1 test_api;
static void *tracked;
static size_t tracked_size, tracked_alignment;
static int tracked_release;
static unsigned live;

static void *
track_alloc(void *address, size_t size, size_t align)
{
	if (address != NULL) {
		live++;
		tracked = address;
		tracked_size = size;
		tracked_alignment = align;
	}
	return address;
}

static void *
allocate(size_t size, size_t align)
{
	return track_alloc(kernel->allocate(size, align), size, align);
}

static void *
allocate_nosleep(size_t size, size_t align)
{
	return track_alloc(kernel->allocate_nosleep(size, align), size, align);
}

static void
release(void *address, size_t size, size_t align)
{
	if (address == tracked) {
		tracked_release = size == tracked_size && align == tracked_alignment;
		size = tracked_size;
		align = tracked_alignment;
		tracked = NULL;
	}
	live--;
	kernel->release(address, size, align);
}

struct calls {
	unsigned constructed;
	unsigned destroyed;
	int reject;
};

static int
construct(void *object, void *private, int flags)
{
	struct calls *calls = private;
	unsigned char *bytes = object;
	calls->constructed++;
	bytes[128] = 42;
	return calls->reject || flags != KM_NOSLEEP;
}

static void
destruct(void *object, void *private)
{
	struct calls *calls = private;
	unsigned char *bytes = object;
	if (bytes[128] == 42)
		calls->destroyed++;
}

static int
check_cache(void)
{
	/* The engine's dynamic-state cache has one 64-byte slot per CPU. */
	kmem_cache_t *state_cache = kmem_cache_create("dtrace_state_cache",
	    kernel->cpu_capacity * 64, 64, NULL, NULL, NULL, NULL, NULL, 0);
	if (state_cache == NULL)
		return 0;
	void *state = kmem_cache_alloc(state_cache, KM_SLEEP);
	int ok = state != NULL && (uintptr_t)state % 64 == 0;
	kmem_cache_free(state_cache, state);
	kmem_cache_destroy(state_cache);
	if (!ok || live != 0)
		return 0;

	struct calls calls = { 0 };
	kmem_cache_t *cache = kmem_cache_create("fixture", 129, 128, construct,
	    destruct, NULL, &calls, NULL, 0);
	if (cache == NULL)
		return 0;
	unsigned char *first = kmem_cache_alloc(cache, KM_NOSLEEP);
	ok = first != NULL && (uintptr_t)first % 128 == 0 &&
	    first[128] == 42 && calls.constructed == 1;
	kmem_cache_free(cache, first);
	calls.reject = 1;
	void *rejected = kmem_cache_alloc(cache, KM_NOSLEEP);
	ok = ok && rejected == NULL && calls.constructed == 2 &&
	    calls.destroyed == 1 && live == 1;
	kmem_cache_free(cache, rejected);
	kmem_cache_destroy(cache);
	return ok && live == 0;
}

int
check_dtrace_kmem(const struct raven_module_api_v1 *api)
{
	kernel = api;
	test_api = *api;
	test_api.size = offsetof(struct raven_module_api_v1, allocate_nosleep);
	if (raven_dtrace_kmem_init(&test_api) != ENOTSUP)
		return 0;
	test_api.size = api->size;
	test_api.allocate = allocate;
	test_api.allocate_nosleep = allocate_nosleep;
	test_api.release = release;
	if (raven_dtrace_kmem_init(&test_api) != 0)
		return 0;

	unsigned char *bytes = kmem_zalloc(129, KM_NOSLEEP | KM_NORMALPRI);
	if (bytes == NULL)
		return 0;
	int ok = (uintptr_t)bytes % _Alignof(max_align_t) == 0;
	for (size_t i = 0; i < 129; i++)
		ok = ok && bytes[i] == 0;
	kmem_free(bytes, 0);
	if (!ok || !tracked_release || live != 0)
		return 0;
	kmem_free(NULL, 0);
	bytes = kmem_alloc(0, KM_SLEEP);
	ok = bytes != NULL;
	kmem_free(bytes, 0);
	if (!ok || live != 0 || kmem_zalloc(SIZE_MAX, KM_NOSLEEP) != NULL ||
	    !check_cache())
		return 0;

	/* Both qtests have only the initial 4 MiB mapped at module init. */
	const size_t large = 8 * 1024 * 1024;
	bytes = kmem_zalloc(large, KM_NOSLEEP);
	if (bytes != NULL) {
		kmem_free(bytes, large);
		return 0;
	}
	bytes = kmem_zalloc(large, KM_SLEEP);
	if (bytes == NULL)
		return 0;
	ok = bytes[0] == 0 && bytes[large - 1] == 0;
	bytes[0] = 0xa5;
	bytes[large - 1] = 0x5a;
	kmem_free(bytes, large);
	bytes = kmem_zalloc(large, KM_NOSLEEP);
	ok = ok && bytes != NULL && bytes[0] == 0 && bytes[large - 1] == 0;
	kmem_free(bytes, 0);
	return ok && live == 0;
}
