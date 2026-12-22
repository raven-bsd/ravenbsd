/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_KTHREAD_H_
#define _RUMP_BWFM_SYS_KTHREAD_H_

#include <rump_kpi.h>
struct lwp;

#define KTHREAD_MUSTJOIN	0x0002
#define KTHREAD_MPSAFE		0x0008

int kthread_create(int pri, int flag, void *ci, void (*func)(void *),
    void *arg, struct lwp **newlp, const char *fmt, ...);
void kthread_exit(int ecode) __dead;

#endif /* _RUMP_BWFM_SYS_KTHREAD_H_ */
