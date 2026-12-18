/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_MUTEX_H
#define RAVEN_DTRACE_SYS_MUTEX_H

#include <raven_module.h>

typedef struct raven_module_mutex kmutex_t;

/* The pinned engine uses the default blocking mutex, with no attributes. */
#define MUTEX_DEFAULT 0
#define MUTEX_HELD(lock) raven_dtrace_mutex_owned(lock)

int raven_dtrace_mutex_owned(const kmutex_t *);
void mutex_init(kmutex_t *, const char *, int, void *);
void mutex_destroy(kmutex_t *);
void mutex_enter(kmutex_t *);
void mutex_exit(kmutex_t *);

#endif
