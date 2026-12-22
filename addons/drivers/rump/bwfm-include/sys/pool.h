/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Fixed-size pool_cache(9) interface backed by librumpuser kmem allocation.
 */
#ifndef _RUMP_BWFM_SYS_POOL_H_
#define _RUMP_BWFM_SYS_POOL_H_

#include <rump_kpi.h>

#define PR_NOWAIT	0x0001
#define PR_WAITOK	0x0002
#define PR_ZERO		0x0008

typedef struct pool_cache *pool_cache_t;

pool_cache_t pool_cache_init(size_t size, u_int align, u_int align_offset,
    int flags, const char *wchan, void *palloc, int ipl,
    int (*ctor)(void *, void *, int), void (*dtor)(void *, void *), void *arg);
void pool_cache_destroy(pool_cache_t pc);
int pool_cache_prime(pool_cache_t pc, int n);
void *pool_cache_get(pool_cache_t pc, int flags);
void pool_cache_put(pool_cache_t pc, void *obj);

#endif /* _RUMP_BWFM_SYS_POOL_H_ */
