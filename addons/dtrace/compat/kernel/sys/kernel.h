/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_KERNEL_H
#define RAVEN_DTRACE_SYS_KERNEL_H

#include <sys/callout.h>
#include <sys/smp.h>

/* FreeBSD's callout tick frequency, from the signed module ABI. */
#define hz (raven_dtrace_callout_hz())

#endif
