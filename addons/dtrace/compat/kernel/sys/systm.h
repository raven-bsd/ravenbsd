/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_SYSTM_H
#define RAVEN_DTRACE_SYS_SYSTM_H

#include <stddef.h>
#ifdef _KERNEL
#include <string.h>
#endif

struct raven_module_api_v1;

/* Bind once in module init, before making the DTrace devices available. */
int raven_dtrace_bind_usercopy(const struct raven_module_api_v1 *);

int copyin(const void *user, void *kernel, size_t size);
int copyout(const void *kernel, void *user, size_t size);

#define bcopy(from, to, size) __builtin_memmove((to), (from), (size))
#define bzero(buffer, size) __builtin_memset((buffer), 0, (size))
#define bcmp(left, right, size) __builtin_memcmp((left), (right), (size))

#endif
