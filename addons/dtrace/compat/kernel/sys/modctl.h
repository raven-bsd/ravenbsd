/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_KERNEL_SYS_MODCTL_H
#define RAVEN_DTRACE_KERNEL_SYS_MODCTL_H

#include <sys/linker.h>

typedef struct raven_module_identity modctl_t;

/* Copy a length-delimited Raven module name as a C string. On error the
 * destination is unchanged. The source and destination must not overlap. */
int raven_dtrace_modctl_name(const modctl_t *, char *, size_t);

#endif
