// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Force-included portability header for the OpenSSH add-on. It repairs libc header gaps without
// modifying upstream OpenSSH or the libc source. No SSH protocol or crypto code lives here.

#ifndef RAVEN_SSH_COMPAT_H
#define RAVEN_SSH_COMPAT_H

/* K600-89 made ravenlibc declare __progname as the BSD `const char *`, while OpenSSH
 * portable (10.6p2) redeclares it as `char *` whenever HAVE___PROGNAME is set. The two
 * declarations conflict in errno.h. Suppress the libc declaration for this TU so the
 * portable declaration wins; the exported symbol and its address are unchanged. The
 * pre-existing visibility is restored immediately after errno.h so every other BSD
 * declaration stays available. This repairs the header gap without changing upstream
 * OpenSSH or the libc source. */
#include <sys/cdefs.h>
#if __BSD_VISIBLE
#undef __BSD_VISIBLE
#define __BSD_VISIBLE 0
#define RAVEN_SSH_RESTORE_BSD_VISIBLE 1
#endif
#include <errno.h>
#ifdef RAVEN_SSH_RESTORE_BSD_VISIBLE
#undef __BSD_VISIBLE
#define __BSD_VISIBLE 1
#undef RAVEN_SSH_RESTORE_BSD_VISIBLE
#endif

#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

/* ravenlibc fcntl.h undefines the SEEK_* constants after including bits/fcntl.h. Restore the
 * standard values so openbsd-compat/bsd-flock.c and the rest of OpenSSH compile. */
#ifndef SEEK_SET
#define SEEK_SET 0
#endif
#ifndef SEEK_CUR
#define SEEK_CUR 1
#endif
#ifndef SEEK_END
#define SEEK_END 2
#endif

/* packet.c/sftp-common.c use the OpenBSD util.h constant; ravenlibc exports fmt_scaled/scan_scaled
 * but not this macro. */
#ifndef FMT_SCALED_STRSIZE
#define FMT_SCALED_STRSIZE 7
#endif

/* ravenlibc paths.h omits the mail/default-PATH constants that session.c (linked only into
 * sshd-session) uses. Keep the values in this portability header; no upstream source changes. */
#ifndef _PATH_MAILDIR
#define _PATH_MAILDIR "/var/mail"
#endif
#ifndef _PATH_STDPATH
#define _PATH_STDPATH "/usr/bin:/bin:/usr/sbin:/sbin"
#endif

/* ravenlibc exports these symbols but some public headers do not declare them. */
void freezero(void *, size_t);
void arc4random_buf(void *, size_t);

#endif /* RAVEN_SSH_COMPAT_H */
