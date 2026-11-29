/* SPDX-License-Identifier: MIT
 * Copyright (c) 2005-2020 Rich Felker, et al.
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: derived from musl:include/errno.h @ 7813e9119eb5fe681b6750b8a033a0490bca0941
 * (no per-file header upstream; covered by musl/COPYRIGHT; public header, notice kept under R-H6)
 *
 * Permission is hereby granted, free of charge, to any person obtaining
 * a copy of this software and associated documentation files (the
 * "Software"), to deal in the Software without restriction, including
 * without limitation the rights to use, copy, modify, merge, publish,
 * distribute, sublicense, and/or sell copies of the Software, and to
 * permit persons to whom the Software is furnished to do so, subject to
 * the following conditions:
 *
 * The above copyright notice and this permission notice shall be
 * included in all copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
 * MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
 * IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
 * CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
 * TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
 * SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
 */

/*
 * RavenBSD: GNU-compatible error_t.  glibc exposes it for _GNU_SOURCE and for
 * the internal __need_error_t used by libltdl; keep both entry points.  This
 * block sits outside the include guard because libltdl defines
 * __need_error_t and includes <errno.h> a second time after an earlier
 * include already closed the guard.
 */
#if defined(_GNU_SOURCE) || defined(__need_error_t)
#ifndef __error_t_defined
#define __error_t_defined 1
typedef int error_t;
#endif
#endif

#ifndef	_ERRNO_H
#define _ERRNO_H

#include <sys/cdefs.h>

#include <bits/errno.h>

/* RavenBSD: Linux-personality errno used by toybox blkid. */
#ifndef ENOMEDIUM
#define ENOMEDIUM 123
#endif

__BEGIN_DECLS

__attribute__((const))
int *__errno_location(void);
#define errno (*__errno_location())

/*
 * RavenBSD: ring-2 compatibility aliases. NetBSD/OpenBSD spell it __errno,
 * FreeBSD __error; both return the same cell as errno.
 */
int *__errno(void);
int *__error(void);

#if __BSD_VISIBLE
extern char *program_invocation_short_name, *program_invocation_name;
extern char *__progname;
#endif

__END_DECLS

#endif
