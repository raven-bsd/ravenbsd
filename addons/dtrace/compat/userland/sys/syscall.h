/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_PROC_EVENT_SYSCALL_H
#define RAVEN_DTRACE_PROC_EVENT_SYSCALL_H

/*
 * The pinned dt_proc.c decoder uses FreeBSD's process-event codes
 * from sys/sys/syscall.h at 133344405f532bd54ff3629a77d4c4e062f01fdb.
 * These are decoder constants, not Raven syscall numbers.
 */
#define SYS_fork 2
#define SYS_execve 59
#define SYS_vfork 66

#endif
