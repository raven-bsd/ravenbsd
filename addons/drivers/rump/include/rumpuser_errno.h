/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Host errno guard for the rump runtime.
 *
 * The unmodified NetBSD lib/librumpuser/rumpuser_errtrans.c switches on the
 * host errno names.  The Raven libc errno header currently assigns ETIME the
 * ELOOP value (62) and ENOATTR the ENODATA value (87), so those cases are
 * duplicate labels and the translation table cannot distinguish them.  The
 * host removes the two names the host libc cannot represent distinctly; the
 * remaining table is the donor file unchanged.  The owning file of the
 * underlying defect is libc/ravenlibc/include/bits/errno.h; this header only
 * lets the separate driver-host add-on build.
 */

#ifndef _RUMPUSER_ERRNO_H_
#define _RUMPUSER_ERRNO_H_

#include <errno.h>

#undef ETIME
#undef ENODATA

#endif /* _RUMPUSER_ERRNO_H_ */
