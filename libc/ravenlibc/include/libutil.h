/*-
 * SPDX-License-Identifier: BSD-3-Clause
 *
 * Copyright (c) 1996  Peter Wemm <peter@FreeBSD.org>.
 * All rights reserved.
 * Copyright (c) 2002 Networks Associates Technology, Inc.
 * All rights reserved.
 *
 * Portions of this software were developed for the FreeBSD Project by
 * ThinkSec AS and NAI Labs, the Security Research Division of Network
 * Associates, Inc.  under DARPA/SPAWAR contract N66001-01-C-8035
 * ("CBOSS"), as part of the DARPA CHATS research program.
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, is permitted provided that the following conditions
 * are met:
 * 1. Redistributions of source code must retain the above copyright
 *    notice, this list of conditions and the following disclaimer.
 * 2. Redistributions in binary form must reproduce the above copyright
 *    notice, this list of conditions and the following disclaimer in the
 *    documentation and/or other materials provided with the distribution.
 * 3. The name of the author may not be used to endorse or promote
 *    products derived from this software without specific prior written
 *    permission.
 *
 * THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
 * ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
 * IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
 * ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
 * FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
 * DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
 * OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
 * HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
 * LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
 * OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
 * SUCH DAMAGE.
 *
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: derived from freebsd:lib/libutil/libutil.h @ 133344405f532bd54ff3629a77d4c4e062f01fdb
 */

#ifndef _LIBUTIL_H_
#define _LIBUTIL_H_

#include <sys/cdefs.h>
#include <sys/types.h>
#include <stdint.h>

struct pidfh;
struct passwd;
/* The login.conf class/capability database (FreeBSD lib/libutil/login_cap.h). */
typedef struct login_cap login_cap_t;
login_cap_t *login_getclass(const char *);
login_cap_t *login_getpwclass(const struct passwd *);
const char *login_getcapstr(login_cap_t *, const char *, const char *, const char *);
uint64_t login_getcapnum(login_cap_t *, const char *, uint64_t, uint64_t);
uint64_t login_getcaptime(login_cap_t *, const char *, uint64_t, uint64_t);
int login_getcapbool(login_cap_t *, const char *, int);
void login_close(login_cap_t *);
int auth_hostok(login_cap_t *, const char *, const char *);
int auth_timeok(login_cap_t *, time_t);

__BEGIN_DECLS
int expand_number(const char *_buf, int64_t *_num);
int forkpty(int *_amaster, char *_name,
    struct termios *_termp, struct winsize *_winp);
int flopen(const char *_path, int _flags, ...);
#if defined(_STDIO_H) || defined(_STDIO_H_)
/* Raven's <stdio.h> uses the musl _STDIO_H guard; the donor uses _STDIO_H_. */
char *fparseln(FILE *_fp, size_t *_len, size_t *_lineno,
    const char _delim[3], int _flags);
#endif
int humanize_number(char *_buf, size_t _len, int64_t _number,
    const char *_suffix, int _scale, int _flags);
int fmt_scaled(long long _number, char *_result);
int scan_scaled(char *_number_w_scale, long long *_result);
int login_tty(int _fd);
int openpty(int *_amaster, int *_aslave, char *_name,
    struct termios *_termp, struct winsize *_winp);
int pidfile(const char *_basename);
int pidfile_close(struct pidfh *_pfh);
int pidfile_fileno(const struct pidfh *_pfh);
int pidfile_signal(const char *pathp, int sig, pid_t *pidptr);
struct pidfh *pidfile_open(const char *_path, mode_t _mode, pid_t *_pidptr);
int pidfile_remove(struct pidfh *_pfh);
int pidfile_write(struct pidfh *_pfh);
__END_DECLS

/* Values for fparseln(3)'s flags parameter. */
#define FPARSELN_UNESCESC 0x01
#define FPARSELN_UNESCCONT 0x02
#define FPARSELN_UNESCCOMM 0x04
#define FPARSELN_UNESCREST 0x08
#define FPARSELN_UNESCALL 0x0f

/* OpenBSD fmt_scaled(3): the buffer holds a sign, four digits, a suffix and the NUL. */
#define FMT_SCALED_STRSIZE 7

/* Values for humanize_number(3)'s flags parameter. */
#define HN_DECIMAL 0x01
#define HN_NOSPACE 0x02
#define HN_B 0x04
#define HN_DIVISOR_1000 0x08
#define HN_IEC_PREFIXES 0x10

/* Values for humanize_number(3)'s scale parameter. */
#define HN_GETSCALE 0x10
#define HN_AUTOSCALE 0x20

#endif /* _LIBUTIL_H_ */
