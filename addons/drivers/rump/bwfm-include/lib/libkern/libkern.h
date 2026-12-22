/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_LIBKERN_H_
#define _RUMP_BWFM_LIBKERN_H_

#include <rump_kpi.h>
#include <strings.h>
#include <sys/endian.h>

static __inline int
consttime_memequal(const void *b1, const void *b2, size_t len)
{
	const volatile uint8_t *p1 = b1;
	const volatile uint8_t *p2 = b2;
	uint8_t diff = 0;

	for (size_t i = 0; i < len; i++)
		diff |= (uint8_t)(p1[i] ^ p2[i]);
	return diff == 0;
}

void *explicit_memset(void *, int, size_t);

#ifndef _RUMP_HAVE_FLS
#define _RUMP_HAVE_FLS
static __inline int
rump_fls(int x)
{
	return x == 0 ? 0 : (int)(sizeof(int) * 8) - __builtin_clz((unsigned int)x);
}
#endif

#endif /* _RUMP_BWFM_LIBKERN_H_ */
