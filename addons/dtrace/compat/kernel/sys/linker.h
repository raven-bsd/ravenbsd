/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_KERNEL_SYS_LINKER_H
#define RAVEN_DTRACE_KERNEL_SYS_LINKER_H

#include <stddef.h>

/* The module owner keeps this view and its name live while DTrace can use
 * them, and serializes changes to the enabled-probe count with unload. */
struct linker_file {
	const char *name;
	size_t name_length;
	unsigned int nenabled;
};

typedef struct linker_file *linker_file_t;

#endif
