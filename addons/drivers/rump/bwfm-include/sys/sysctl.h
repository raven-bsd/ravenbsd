/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_SYSCTL_H_
#define _RUMP_BWFM_SYS_SYSCTL_H_

#include <sys/systm.h>

#define CTLTYPE_STRING		3
#define CTLTYPE_QUAD		5
#define CTLTYPE_STRUCT		6
#define CTLFLAG_READONLY	0x0000
#define CTLFLAG_PERMANENT	0x0010
#define CTLFLAG_OWNDESC		0x0020
#define CTLFLAG_UNSIGNED	0x0040
#define CTL_KERN		1
#define CTL_NET			4
#define CTL_QUERY		(-2)
#define SYSCTL_VERS_MASK	0xff000000
#define SYSCTL_VERS_1		0x01000000
#define SYSCTL_SETUP_PROTO(name) void name(struct sysctllog **)
#define SYSCTL_SETUP(name, desc) void name(struct sysctllog **clog)
#define SYSCTLFN_PROTO		const int *name, u_int namelen, void *oldp, \
				size_t *oldlenp, const void *newp, \
				size_t newlen, const int *oname, \
				struct lwp *l, const struct sysctlnode *rnode
#define SYSCTLFN_ARGS		SYSCTLFN_PROTO
#define SYSCTLFN_CALL(node)	name, namelen, oldp, oldlenp, newp, newlen, \
				oname, l, (node)

struct sysctlnode {
	int sysctl_num;
	int sysctl_flags;
	const char *sysctl_name;
	void *sysctl_data;
	size_t sysctl_size;
	int (*sysctl_func)(SYSCTLFN_PROTO);
};

static __inline int
sysctl_lookup(SYSCTLFN_PROTO)
{
	(void)name; (void)namelen; (void)oldp; (void)oldlenp;
	(void)newp; (void)newlen; (void)oname; (void)l; (void)rnode;
	return EOPNOTSUPP;
}

int sysctl_query(SYSCTLFN_ARGS);

#endif /* _RUMP_BWFM_SYS_SYSCTL_H_ */
