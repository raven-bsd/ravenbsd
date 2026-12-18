/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_SOCKET_H
#define RAVEN_DTRACE_SYS_SOCKET_H

/* Preserve the Raven socket and address ABI without reusing the userspace
 * peer-credential tag for the engine's kernel credential snapshot. */
#define ucred raven_libc_socket_ucred
#include_next <sys/socket.h>
#undef ucred

#endif
