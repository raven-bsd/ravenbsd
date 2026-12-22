/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Kernel malloc type names.  Drivers that malloc in the kernel use the
 * kmem allocator in the rump host.
 */

#ifndef _RUMP_SYS_MALLOC_H_
#define _RUMP_SYS_MALLOC_H_

#include <rump_kpi.h>

#define M_DEVBUF	1
#define M_TEMP		2
#define M_WAITOK	0
#define M_NOWAIT	1
#define M_ZERO		0x0002

void *kern_malloc(unsigned long, int);
void *kern_realloc(void *, unsigned long, int);
void kern_free(void *);

#define malloc(size, type, flags)	kern_malloc(size, flags)
#define free(addr, type)		kern_free(addr)
#define realloc(ptr, size, type, flags)	kern_realloc(ptr, size, flags)

#endif /* _RUMP_SYS_MALLOC_H_ */
