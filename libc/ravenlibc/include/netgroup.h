/* SPDX-License-Identifier: BSD-2-Clause
 * Copyright (c) 1994 Christos Zoulas
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: derived from netbsd:include/netgroup.h @
 * 36eddebcc36cb0775aa2962005b9c05419a6ff01 (BSD-2-Clause).  The symbol
 * names and the public structure are the NetBSD netgroup interface; the
 * implementation is a Rust port of the FreeBSD local-file lookup.
 */
#ifndef _NETGROUP_H_
#define _NETGROUP_H_

#include <sys/cdefs.h>

#define _PATH_NETGROUP		"/etc/netgroup"

#define _NG_ERROR	-1
#define _NG_NONE	 0
#define _NG_NAME	 1
#define _NG_GROUP	 2

struct netgroup {
	char *ng_host;
	char *ng_user;
	char *ng_domain;
	struct netgroup *ng_next;
};

__BEGIN_DECLS
void setnetgrent(const char *);
int getnetgrent(const char **, const char **, const char **);
void endnetgrent(void);
int innetgr(const char *, const char *, const char *, const char *);
__END_DECLS

#endif /* !_NETGROUP_H_ */
