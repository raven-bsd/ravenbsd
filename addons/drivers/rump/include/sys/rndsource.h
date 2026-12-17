/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RUMP_HOST_RNDSOURCE_H
#define RUMP_HOST_RNDSOURCE_H
#include <rump_kpi.h>
typedef struct {
	const char *name;
	uint64_t samples;
} krndsource_t;
#define RND_TYPE_NET 1
#define RND_FLAG_DEFAULT 0
void rnd_attach_source(krndsource_t *, const char *, unsigned int, unsigned int);
void rnd_add_uint32(krndsource_t *, uint32_t);
#endif
