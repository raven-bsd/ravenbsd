/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_JAIL_H
#define RAVEN_DTRACE_SYS_JAIL_H

/* Raven root anchors restrict path lookup without creating a jail. For the
 * DTrace jail built-ins, use the FreeBSD prison0 identity. */
#define RAVEN_DTRACE_GLOBAL_JAIL_ID 0U
#define RAVEN_DTRACE_GLOBAL_JAIL_NAME "0"

#endif
