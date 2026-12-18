/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_MODULE_H
#define RAVEN_MODULE_H

#include <stddef.h>
#include <stdint.h>

#define RAVEN_MODULE_ABI_V1 1

/* ABI v1 also resolves the usual C memcpy, memmove, memset, and memcmp
 * symbols for freestanding compiler-generated calls. */

struct raven_module_api_v1 {
	uint32_t version;
	uint32_t size;
	/* Zeroed allocation, or NULL if the request cannot be satisfied. */
	void *(*allocate)(size_t size, size_t alignment);
	/* Release with the original size and alignment. NULL is accepted. */
	void (*release)(void *address, size_t size, size_t alignment);
	/* Nanoseconds on Raven's monotonic clock. */
	uint64_t (*monotonic_ns)(void);
	/* Nanoseconds since the Unix epoch, using the kernel's cached clock. */
	uint64_t (*realtime_ns)(void);
	/* Copy against the active user address space in thread context. Return
	 * zero or positive errno. Zero bytes touch neither pointer; a fault can
	 * leave a partial copy. The kernel buffer must be valid for the copy.
	 * Check size before using these appended fields. */
	int (*copy_from_user)(const void *user, void *kernel, size_t size);
	int (*copy_to_user)(const void *kernel, void *user, size_t size);
};

/* A nonzero init result refuses the module. Init must undo its side effects on failure. */
int32_t raven_module_init(const struct raven_module_api_v1 *);

/* A nonzero fini result leaves the module loaded. */
int32_t raven_module_fini(void);

#endif
