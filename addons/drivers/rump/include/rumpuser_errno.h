/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Host errno surface for the rump runtime.
 *
 * The unmodified NetBSD lib/librumpuser/rumpuser_errtrans.c switches on the host errno
 * names under #ifdef. Raven's native errno namespace is the FreeBSD 1..97 set; the
 * Solaris/STREAMS and Linux compatibility names live behind _RAVEN_COMPAT_ERRNO in
 * <errno.h> and are not defined here, so the donor translation table compiles without
 * hiding a name.
 */

#ifndef _RUMPUSER_ERRNO_H_
#define _RUMPUSER_ERRNO_H_

#include <errno.h>

#endif /* _RUMPUSER_ERRNO_H_ */
