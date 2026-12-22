/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_SYSTM_H_
#define _RUMP_BWFM_SYS_SYSTM_H_

#include_next <sys/systm.h>

#ifndef PRI_NONE
#define PRI_NONE	0
#endif
#ifndef PRI_SOFTBIO
#define PRI_SOFTBIO	2
#endif
#ifndef PF_LINK
#define PF_LINK		AF_LINK
#endif
typedef uintptr_t vaddr_t;
extern int max_linkhdr;
extern char hostname[MAXHOSTNAMELEN];
extern int hostnamelen;
char *kmem_asprintf(const char *, ...) __printflike(1, 2);
void *explicit_memset(void *, int, size_t);
void hexdump(int (*)(const char *, ...), const char *, const void *, size_t);
int copyin(const void *, void *, size_t);
bool cpu_intr_p(void);
int getticks(void);
int ppsratecheck(struct timeval *, int *, int);
int ratecheck(struct timeval *, const struct timeval *);
unsigned int atomic_dec_uint_nv(volatile unsigned int *);
size_t cprng_fast(void *, size_t);

#endif /* _RUMP_BWFM_SYS_SYSTM_H_ */
