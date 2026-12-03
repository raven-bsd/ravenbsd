/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 1992, 1993
 *	The Regents of the University of California.  All rights reserved.
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: `struct xucred` and `XUCRED_VERSION` are derived from
 * freebsd:sys/sys/ucred.h @ 133344405f532bd54ff3629a77d4c4e062f01fdb
 * (BSD-3-Clause).  The peer-credential object is the Solaris API consumers
 * probe for; its accessors are inline field reads of the record the kernel
 * writes (see `compat/getpeerucred.rs`), so no C trampoline is needed.
 */
#ifndef _SYS_UCRED_H_
#define _SYS_UCRED_H_

#include <sys/cdefs.h>
#include <sys/types.h>
#include <stdlib.h>

#define XU_NGROUPS	16

/* User-visible peer credentials of a local-domain socket. */
struct xucred {
	u_int cr_version;
	uid_t cr_uid;
	short cr_ngroups;
	union {
		struct {
			gid_t cr_gid;
			gid_t cr_sgroups[XU_NGROUPS - 1];
		};
		gid_t cr_groups[XU_NGROUPS];
	};
};

#define XUCRED_VERSION	0

/*
 * The peer-credential object.  The field order is the layout
 * `getpeerucred()` fills; programs use the accessors below.
 */
struct ucred {
	pid_t pid;
	uid_t uid;
	gid_t gid;
};

typedef struct ucred ucred_t;

__BEGIN_DECLS
int getpeerucred(int, ucred_t **);
__END_DECLS

static __inline__ uid_t
ucred_geteuid(const ucred_t *uc)
{
	return (uc->uid);
}

static __inline__ uid_t
ucred_getruid(const ucred_t *uc)
{
	return (uc->uid);
}

static __inline__ gid_t
ucred_getegid(const ucred_t *uc)
{
	return (uc->gid);
}

static __inline__ gid_t
ucred_getrgid(const ucred_t *uc)
{
	return (uc->gid);
}

static __inline__ pid_t
ucred_getpid(const ucred_t *uc)
{
	return (uc->pid);
}

#define ucred_free(uc)	free(uc)

#endif /* _SYS_UCRED_H_ */
