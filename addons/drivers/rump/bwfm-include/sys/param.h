/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_PARAM_H_
#define _RUMP_BWFM_SYS_PARAM_H_

#include_next <sys/param.h>
#include <sys/malloc.h>

#ifndef NBBY
#define NBBY	8
#endif
#ifndef MAXPHYS
#define MAXPHYS	65536
#endif
#ifndef setbit
#define setbit(a, i)	(((uint8_t *)(a))[(i) / NBBY] |= (uint8_t)(1U << ((i) % NBBY)))
#endif
#ifndef clrbit
#define clrbit(a, i)	(((uint8_t *)(a))[(i) / NBBY] &= (uint8_t)~(1U << ((i) % NBBY)))
#endif
#ifndef isset
#define isset(a, i)	((((const uint8_t *)(a))[(i) / NBBY] & (1U << ((i) % NBBY))) != 0)
#endif
#ifndef isclr
#define isclr(a, i)	((((const uint8_t *)(a))[(i) / NBBY] & (1U << ((i) % NBBY))) == 0)
#endif
#ifndef powerof2
#define powerof2(x)	((((x) - 1) & (x)) == 0)
#endif
#ifndef mstohz
#define mstohz(ms)	(ms)
#endif
#ifndef hztoms
#define hztoms(t)	(t)
#endif

#endif /* _RUMP_BWFM_SYS_PARAM_H_ */
