/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_MALLOC_H_
#define _RUMP_BWFM_SYS_MALLOC_H_

#include_next <sys/malloc.h>

struct malloc_type {
	const char *ks_shortdesc;
};

#define MALLOC_DECLARE(type) extern struct malloc_type type[1]
#define MALLOC_DEFINE(type, shortdesc, longdesc) \
	struct malloc_type type[1] = { { (shortdesc) } }

#endif /* _RUMP_BWFM_SYS_MALLOC_H_ */
