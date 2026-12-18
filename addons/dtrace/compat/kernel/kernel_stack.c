/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include "kernel_stack.h"

uintptr_t
dtrace_caller(int aframes)
{
	/* Both pinned ISA backends select the slow stack path for this lookup. */
	(void)aframes;
	return UINTPTR_MAX;
}

void
dtrace_getpcstack(uintptr_t *pcs, int limit, int aframes, uint32_t *intrpc)
{
	if (limit <= 0)
		return;
	if (intrpc != NULL) {
		*pcs++ = (uintptr_t)intrpc;
		limit--;
	}
	size_t capacity = (size_t)limit;
	size_t skip = aframes < 0 ? 0 : (size_t)aframes;
	size_t written = raven_dtrace_kernel_stack(
	    (uintptr_t)__builtin_frame_address(0), skip, pcs, capacity);
	for (size_t i = written; i < capacity; i++)
		pcs[i] = 0;
}

int
dtrace_getstackdepth(int aframes)
{
	size_t skip = aframes < 0 ? 0 : (size_t)aframes;
	return (int)raven_dtrace_kernel_stack(
	    (uintptr_t)__builtin_frame_address(0), skip, NULL, SIZE_MAX);
}
