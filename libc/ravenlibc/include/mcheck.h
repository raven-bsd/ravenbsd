/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original declaration header for the malloc consistency-checking
 * interface.  The status names, enumeration and function signatures are the
 * published interface; the semantics were read from the GNU C library
 * mcheck.h for reference only.  No LGPL text is copied.
 */
#ifndef _MCHECK_H
#define _MCHECK_H

#include <sys/cdefs.h>

__BEGIN_DECLS

enum mcheck_status {
	MCHECK_DISABLED = -1,
	MCHECK_OK,
	MCHECK_FREE,
	MCHECK_HEAD,
	MCHECK_TAIL
};

int mcheck(void (*abortfunc)(enum mcheck_status));
int mcheck_pedantic(void (*abortfunc)(enum mcheck_status));
void mcheck_check_all(void);
enum mcheck_status mprobe(void *ptr);
void mtrace(void);
void muntrace(void);

__END_DECLS

#endif /* _MCHECK_H */
