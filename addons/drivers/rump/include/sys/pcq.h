/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Producer/consumer queue used by the TX interrupt path.  The rump host is
 * single threaded, so the queue is a bounded FIFO with no sleeping.
 */

#ifndef _RUMP_SYS_PCQ_H_
#define _RUMP_SYS_PCQ_H_

#include <rump_kpi.h>

typedef struct pcq pcq_t;

pcq_t *pcq_create(size_t maxitems, int flags);
void pcq_destroy(pcq_t *);
int pcq_put(pcq_t *, void *);
void *pcq_get(pcq_t *);

#endif /* _RUMP_SYS_PCQ_H_ */
