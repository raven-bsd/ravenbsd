/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_MUTEX_H
#define RAVEN_DTRACE_SYS_MUTEX_H

#include <sys/_mutex.h>

typedef struct raven_module_mutex kmutex_t;

/* The pinned engine uses the default blocking mutex, with no attributes. */
#define MUTEX_DEFAULT 0
#define MUTEX_HELD(lock) raven_dtrace_mutex_owned(lock)
#define MUTEX_NOT_HELD(lock) (!MUTEX_HELD(lock))

int raven_dtrace_mutex_owned(const kmutex_t *);
void mutex_init(kmutex_t *, const char *, int, void *);
void mutex_destroy(kmutex_t *);
void mutex_enter(kmutex_t *);
void mutex_exit(kmutex_t *);

static inline void
raven_dtrace_mtx_init(struct mtx *lock, const char *name)
{
	mutex_init(&lock->native, name, MUTEX_DEFAULT, NULL);
}

static inline void
mtx_destroy(struct mtx *lock)
{
	mutex_destroy(&lock->native);
}

static inline void
mtx_lock(struct mtx *lock)
{
	mutex_enter(&lock->native);
}

static inline void
mtx_unlock(struct mtx *lock)
{
	mutex_exit(&lock->native);
}

static inline int
mtx_owned(const struct mtx *lock)
{
	return MUTEX_HELD(&lock->native);
}

#endif
