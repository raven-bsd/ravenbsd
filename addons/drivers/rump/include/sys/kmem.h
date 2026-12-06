/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Kernel memory allocation names.  The rump host runs as a userland process,
 * so these are the librumpuser allocator behind the kernel API.
 */

#ifndef _RUMP_SYS_KMEM_H_
#define _RUMP_SYS_KMEM_H_

#include <rump_kpi.h>

void *kmem_alloc(size_t, int);
void *kmem_zalloc(size_t, int);
void kmem_free(void *, size_t);

#endif /* _RUMP_SYS_KMEM_H_ */
