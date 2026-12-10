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

#ifndef	_ERRNO_H
#define _ERRNO_H

#include <sys/cdefs.h>

#include <bits/errno.h>

/*
 * RavenBSD: opt-in compatibility error names.
 *
 * The native namespace is the FreeBSD 1..97 set (abi/errno.toml). Three names that ported
 * BSD software expects are not in that set:
 *
 *   ETIME, EBADFD  Solaris/STREAMS names (illumos sys/errno.h:121 and :143). Their Solaris
 *                  numbers 62 and 81 equal the native ELOOP and ENEEDAUTH, so they take 1000
 *                  and 1001 from the retired C36 BSD-extra range 1000..1013
 *                  (raven-libc-abi::errno::Errno::is_bsd_extra), which no native error uses.
 *   ENODATA        the Linux spelling of the missing-attribute error; it aliases ENOATTR (87).
 *
 * A source file that needs them defines _RAVEN_COMPAT_ERRNO before including <errno.h>.
 * They stay outside the default native surface so every switch over native errno values
 * (libstdc++ system_error, the rump host translation) is collision-free.
 */
#ifdef _RAVEN_COMPAT_ERRNO
#ifndef ETIME
#define ETIME 1000
#endif
#ifndef EBADFD
#define EBADFD 1001
#endif
#ifndef ENODATA
#define ENODATA ENOATTR
#endif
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
#endif

__END_DECLS

#endif
