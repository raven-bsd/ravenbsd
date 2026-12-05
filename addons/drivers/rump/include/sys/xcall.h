/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Cross-call barrier names.  The rump host has one CPU and one thread, so a
 * barrier is a compiler/CPU fence.
 */

#ifndef _RUMP_SYS_XCALL_H_
#define _RUMP_SYS_XCALL_H_

#include <rump_kpi.h>

static __inline void
xc_barrier(uint64_t flags)
{
	(void)flags;
	__sync_synchronize();
}

#endif /* _RUMP_SYS_XCALL_H_ */
