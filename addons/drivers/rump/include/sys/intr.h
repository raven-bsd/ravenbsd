/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Soft-interrupt registration for the rump host.  The host is single
 * threaded: a scheduled soft interrupt runs from the host service loop after
 * the interrupt handler returns, never from inside a driver lock.
 */

#ifndef _RUMP_SYS_INTR_H_
#define _RUMP_SYS_INTR_H_

#include <rump_kpi.h>

#define SOFTINT_CLOCK	0x0001
#define SOFTINT_BIO	0x0002
#define SOFTINT_NET	0x0004
#define SOFTINT_SERIAL	0x0008
#define SOFTINT_MPSAFE	0x0100

typedef void (*softint_func_t)(void *);

void *softint_establish(unsigned int flags, softint_func_t func, void *arg);
void softint_schedule(void *cookie);
void softint_disestablish(void *cookie);
void rump_host_softint_run(void);

#endif /* _RUMP_SYS_INTR_H_ */
