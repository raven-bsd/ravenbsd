/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_KMEM_H
#define RAVEN_DTRACE_SYS_KMEM_H

#include <stddef.h>
#include <stdint.h>

struct raven_module_api_v1;
typedef struct kmem_cache kmem_cache_t;
typedef struct vmem vmem_t;

#define KM_NOSLEEP 0x0001
#define KM_SLEEP 0x0002
#define KM_NORMALPRI 0

/* Bind once before engine allocation. The API table lives with the module. */
int raven_dtrace_kmem_init(const struct raven_module_api_v1 *);
void raven_dtrace_kmem_fini(void);
uint64_t raven_dtrace_buffer_limit(int);

/* KM_SLEEP can grow Raven's heap and follows its allocation-error policy.
 * KM_NOSLEEP tries the mapped heap and returns NULL on failure. */
void *kmem_alloc(size_t, int);
/* Raven returns zeroed memory for both entry points. */
#define kmem_zalloc kmem_alloc
void kmem_free(void *, size_t);

kmem_cache_t *kmem_cache_create(const char *, size_t, size_t,
    int (*)(void *, void *, int), void (*)(void *, void *),
    void (*)(void *), void *, vmem_t *, int);
/* Destroy only after all objects and concurrent users have gone away. */
void kmem_cache_destroy(kmem_cache_t *);
void *kmem_cache_alloc(kmem_cache_t *, int);
void kmem_cache_free(kmem_cache_t *, void *);

#endif
