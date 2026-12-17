/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RAVEN_HOST_SYSCALL_H
#define RAVEN_HOST_SYSCALL_H

/* Generated from crates/raven-abi/src/syscall.rs by the host build. */
#include "raven_host_numbers.h"

static inline long
raven_syscall6(long nr, long a0, long a1, long a2, long a3, long a4, long a5)
{
#if defined(__x86_64__)
	register long r10 __asm__("r10") = a3;
	register long r8 __asm__("r8") = a4;
	register long r9 __asm__("r9") = a5;
	long result;
	__asm__ volatile("syscall" : "=a"(result)
	    : "a"(nr), "D"(a0), "S"(a1), "d"(a2),
	      "r"(r10), "r"(r8), "r"(r9) : "rcx", "r11", "memory");
	return result;
#elif defined(__aarch64__)
	register long x8 __asm__("x8") = nr;
	register long x0 __asm__("x0") = a0;
	register long x1 __asm__("x1") = a1;
	register long x2 __asm__("x2") = a2;
	register long x3 __asm__("x3") = a3;
	register long x4 __asm__("x4") = a4;
	register long x5 __asm__("x5") = a5;
	__asm__ volatile("svc #0" : "+r"(x0)
	    : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5)
	    : "memory", "cc");
	return x0;
#else
#error Unsupported Raven driver-host architecture
#endif
}

static inline long
raven_syscall1(long nr, long a0)
{
	return raven_syscall6(nr, a0, 0, 0, 0, 0, 0);
}

static inline long
raven_syscall2(long nr, long a0, long a1)
{
	return raven_syscall6(nr, a0, a1, 0, 0, 0, 0);
}
#endif
