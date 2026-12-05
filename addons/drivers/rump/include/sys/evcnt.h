/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Event counters used by the drivers for diagnostics.  The counters are
 * real and attributed; only the sysctl plumbing that would expose them is
 * outside the rump host.
 */

#ifndef _RUMP_SYS_EVCNT_H_
#define _RUMP_SYS_EVCNT_H_

#include <rump_kpi.h>

#define EVCNT_TYPE_MISC	0
#define EVCNT_TYPE_INTR	1

struct evcnt {
	uint64_t ev_count;
	const char *ev_name;
	const char *ev_group;
	struct evcnt *ev_next;
};

void evcnt_attach_dynamic(struct evcnt *, int, struct evcnt *,
    const char *, const char *);
void evcnt_detach(struct evcnt *);

#endif /* _RUMP_SYS_EVCNT_H_ */
