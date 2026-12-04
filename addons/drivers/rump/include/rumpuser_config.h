/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Host configuration for the unmodified NetBSD lib/librumpuser sources.
 * rumpuser_port.h includes this file when RUMPUSER_CONFIG is defined, which
 * is the NetBSD-supported way to describe a non-NetBSD host.  Only features
 * the Raven libc actually provides are enabled; the BSD-2-Clause NetBSD
 * sources themselves are not modified.
 */

#ifndef _RUMPUSER_CONFIG_H_
#define _RUMPUSER_CONFIG_H_

#define HAVE_ALIGNED_ALLOC 1
#define HAVE_ARC4RANDOM_BUF 1
#define HAVE_CLOCK_GETTIME 1
#define HAVE_CLOCKID_T 1
#define HAVE_CLOCK_NANOSLEEP 1
#define HAVE_GETENV_R 1
#define HAVE_GETPROGNAME 1
#define HAVE_INTTYPES_H 1
#define HAVE_MEMORY_H 1
#define HAVE_POSIX_MEMALIGN 1
#define HAVE_SETPROGNAME 1
#define HAVE_STDINT_H 1
#define HAVE_STDLIB_H 1
#define HAVE_STRING_H 1
#define HAVE_SYS_CDEFS_H 1
#define HAVE_SYS_STAT_H 1
#define HAVE_SYS_TIME_H 1
#define HAVE_SYS_TYPES_H 1
#define HAVE_UNISTD_H 1

#define PACKAGE_BUGREPORT ""
#define PACKAGE_NAME "rumpuser-raven"
#define PACKAGE_STRING "rumpuser-raven 999"
#define PACKAGE_TARNAME "rumpuser-raven"
#define PACKAGE_URL ""
#define PACKAGE_VERSION "999"
#define STDC_HEADERS 1

#endif /* _RUMPUSER_CONFIG_H_ */
