/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS__MUTEX_H
#define RAVEN_DTRACE_SYS__MUTEX_H

#include <raven_module.h>

/* FreeBSD's ID allocator takes a struct mtx. Raven supplies a blocking
 * kernel mutex; this is not the FreeBSD lock_object or owner-word layout. */
struct mtx {
	struct raven_module_mutex native;
};

#endif
