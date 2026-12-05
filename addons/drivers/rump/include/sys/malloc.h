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

#endif /* _RUMP_SYS_MALLOC_H_ */
