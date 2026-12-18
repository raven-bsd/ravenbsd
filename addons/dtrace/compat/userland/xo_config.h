/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_XO_CONFIG_H
#define RAVEN_DTRACE_XO_CONFIG_H

/* Capabilities provided by the Raven sysroot. */
#define HAVE_DLFCN_H 1
#define HAVE_HUMANIZE_NUMBER 1
#define HAVE_STDIO_EXT_H 1
#define HAVE___FLBF 1
#define HAVE_THREAD_LOCAL THREAD_LOCAL_before

#define LIBXO_VERSION "1.6.0"
#define LIBXO_VERSION_EXTRA ""
#define LIBXO_VERSION_NUMBER 1006000
#define LIBXO_VERSION_STRING "1006000"
#define XO_ENCODERDIR "/usr/lib/libxo/encoder"

#endif
