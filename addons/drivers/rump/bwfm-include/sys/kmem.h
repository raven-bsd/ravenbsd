/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_KMEM_H_
#define _RUMP_BWFM_SYS_KMEM_H_

#include_next <sys/kmem.h>

void *kmem_intr_zalloc(size_t, int);
void kmem_intr_free(void *, size_t);

#endif /* _RUMP_BWFM_SYS_KMEM_H_ */
