/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <sys/atomic.h>

/* The engine passes slots holding several different object pointer types. */
typedef void *opaque_pointer __attribute__((may_alias));

uint32_t
dtrace_cas32(uint32_t *target, uint32_t expected, uint32_t replacement)
{
	__atomic_compare_exchange_n(target, &expected, replacement, 0,
	    __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
	return expected;
}

void *
dtrace_casptr(volatile void *target, volatile void *expected,
    volatile void *replacement)
{
	volatile opaque_pointer *slot = target;
	opaque_pointer previous = (void *)expected;
	__atomic_compare_exchange_n(slot, &previous, (void *)replacement, 0,
	    __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
	return previous;
}

void
dtrace_membar_producer(void)
{
	__atomic_thread_fence(__ATOMIC_RELEASE);
}

void
dtrace_membar_consumer(void)
{
	__atomic_thread_fence(__ATOMIC_ACQUIRE);
}
