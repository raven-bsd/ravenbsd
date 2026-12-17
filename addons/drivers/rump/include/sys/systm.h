/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Kernel runtime declarations for the rump host.  The libc supplies the
 * string and formatted-output primitives; the host shim supplies the kernel
 * services (kmem, locks, time) and these prototypes keep the drivers on the
 * NetBSD names.
 */

#ifndef _RUMP_SYS_SYSTM_H_
#define _RUMP_SYS_SYSTM_H_

#include <rump_kpi.h>
#include <sys/param.h>
#include <sys/cpu.h>

extern int ncpu;
extern int cold;

void panic(const char *, ...) __dead __printflike(1, 2);
void aprint_set_verbose(int);

int splnet(void);
int splx(int);
int splraise(int);
int spllower(int);

int kpreempt_disable_count(void);
void kpreempt_disable(void);
void kpreempt_enable(void);
int kpause(const char *, bool, int, kmutex_t *);
int copyout(const void *, void *, size_t);

#define PRI_SOFTNET 3

struct lwp;
extern struct lwp *curlwp;

#define container_of(ptr, type, member) \
	((type *)((char *)(ptr) - offsetof(type, member)))

#define CTLTYPE_NODE	1
#define CTLTYPE_INT	2
#define CTLTYPE_BOOL	4
#define CTLFLAG_READWRITE	0x0001
#define CTL_CREATE	1
#define CTL_EOL		(-1)
#define CTL_HW		6
#define SYSCTL_DESCR(s)	(s)

struct sysctllog;
struct sysctlnode;

int sysctl_createv(struct sysctllog **, int, const struct sysctlnode **,
    const struct sysctlnode **, int, int, const char *, const char *, ...);
void sysctl_teardown(struct sysctllog **);
char *snprintb(char *, size_t, const char *, uint64_t);

#endif /* _RUMP_SYS_SYSTM_H_ */
