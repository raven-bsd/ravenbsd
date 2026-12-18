/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_KERNEL_SYS_PROCESSOR_H
#define RAVEN_DTRACE_KERNEL_SYS_PROCESSOR_H

/* Preserve the signed DTrace CPU selector and its ioctl payload type. */
typedef int processorid_t;

/* The caller must prevent migration while using the returned CPU slot. */
processorid_t raven_dtrace_current_cpu(void);
#define getcpuid() (raven_dtrace_current_cpu())

#endif
