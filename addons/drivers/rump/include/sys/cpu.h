/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * CPU and preemption names for the single-threaded rump host.
 */

#ifndef _RUMP_SYS_CPU_H_
#define _RUMP_SYS_CPU_H_

#include <rump_kpi.h>

#define cpu_number() 0
#define curcpu() 0
#define cpu_index(cpu) ((void)(cpu), 0)
#define CPU_IS_PRIMARY(ci) 1

static __inline int
kpreempt_disabled(void)
{
	return 1; /* Host callbacks are serialized and never preempt one another. */
}

#endif /* _RUMP_SYS_CPU_H_ */
