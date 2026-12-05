/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Single-threaded atomic accessors for the rump host.  The host has one
 * thread, so relaxed CPU ordering is sufficient; the compiler barriers keep
 * the language semantics of the driver.
 */

#ifndef _RUMP_SYS_ATOMIC_H_
#define _RUMP_SYS_ATOMIC_H_

#include <rump_kpi.h>

#define atomic_load_relaxed(p) __atomic_load_n((p), __ATOMIC_RELAXED)
#define atomic_store_relaxed(p, v) __atomic_store_n((p), (v), __ATOMIC_RELAXED)
#define atomic_load_acquire(p) __atomic_load_n((p), __ATOMIC_ACQUIRE)
#define atomic_store_release(p, v) __atomic_store_n((p), (v), __ATOMIC_RELEASE)
#define atomic_inc_uint(p) __atomic_add_fetch((p), 1, __ATOMIC_SEQ_CST)
#define atomic_dec_uint(p) __atomic_sub_fetch((p), 1, __ATOMIC_SEQ_CST)
#define atomic_inc_32(p) __atomic_add_fetch((p), 1, __ATOMIC_SEQ_CST)
#define atomic_dec_32(p) __atomic_sub_fetch((p), 1, __ATOMIC_SEQ_CST)
#define atomic_cas_uint(p, o, n) \
	__sync_val_compare_and_swap((p), (o), (n))
#define atomic_swap_uint(p, v) __atomic_exchange_n((p), (v), __ATOMIC_SEQ_CST)
#define membar_producer() __atomic_thread_fence(__ATOMIC_RELEASE)
#define membar_consumer() __atomic_thread_fence(__ATOMIC_ACQUIRE)
#define membar_sync() __atomic_thread_fence(__ATOMIC_SEQ_CST)
#define membar_enter() __atomic_thread_fence(__ATOMIC_SEQ_CST)
#define membar_exit() __atomic_thread_fence(__ATOMIC_SEQ_CST)

#endif /* _RUMP_SYS_ATOMIC_H_ */
