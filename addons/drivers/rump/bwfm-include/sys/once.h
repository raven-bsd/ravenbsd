/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_ONCE_H_
#define _RUMP_BWFM_SYS_ONCE_H_

#include <rump_kpi.h>

typedef struct {
	int o_status;
	int o_error;
} once_t;

#define ONCE_DECL(o)	once_t o = { 0, 0 }

static __inline int
RUN_ONCE(once_t *o, int (*fn)(void))
{
	if (o->o_status == 0) {
		o->o_error = fn();
		o->o_status = 1;
	}
	return o->o_error;
}

#endif /* _RUMP_BWFM_SYS_ONCE_H_ */
