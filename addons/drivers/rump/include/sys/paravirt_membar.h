/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Paravirtual memory barriers.  The virtio ring uses these around descriptor
 * publication; on x86 the compiler fence plus a full CPU barrier is correct
 * for the single-threaded host.
 */

#ifndef _RUMP_SYS_PARAVIRT_MEMBAR_H_
#define _RUMP_SYS_PARAVIRT_MEMBAR_H_

#include <rump_kpi.h>

#define virt_mb() __sync_synchronize()
#define virt_rmb() __sync_synchronize()
#define virt_wmb() __sync_synchronize()

static __inline void paravirt_membar_sync(void) { __sync_synchronize(); }

#endif /* _RUMP_SYS_PARAVIRT_MEMBAR_H_ */
