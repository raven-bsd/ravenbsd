/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Kernel-style constants the unmodified NetBSD drivers expect.
 */

#ifndef _RUMP_SYS_PARAM_H_
#define _RUMP_SYS_PARAM_H_

#include <sys/types.h>
#include <rump_kpi.h>

#ifndef NBPG
#define NBPG 4096
#endif
#ifndef PAGE_SIZE
#define PAGE_SIZE NBPG
#endif
#ifndef PAGE_SHIFT
#define PAGE_SHIFT 12
#endif
#ifndef PGOFSET
#define PGOFSET (PAGE_SIZE - 1)
#endif
#ifndef MAXCOMLEN
#define MAXCOMLEN 16
#endif
#ifndef MAXPATHLEN
#define MAXPATHLEN 1024
#endif
#ifndef MAXHOSTNAMELEN
#define MAXHOSTNAMELEN 256
#endif
#ifndef DEV_BSIZE
#define DEV_BSIZE 512
#endif

#define uimin(a, b) ((a) < (b) ? (a) : (b))
#define uimax(a, b) ((a) > (b) ? (a) : (b))
#define ulmin(a, b) ((a) < (b) ? (a) : (b))
#define ulmax(a, b) ((a) > (b) ? (a) : (b))
#define imin(a, b) ((a) < (b) ? (a) : (b))
#define imax(a, b) ((a) > (b) ? (a) : (b))

#ifndef __arraycount
#define __arraycount(a) (sizeof(a) / sizeof((a)[0]))
#endif

#endif /* _RUMP_SYS_PARAM_H_ */
