/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_OFFLINE_TEST_SYSCALL_H
#define RAVEN_DTRACE_OFFLINE_TEST_SYSCALL_H

/*
 * The unused process-event path in dt_proc.c needs FreeBSD's event codes
 * from sys/sys/syscall.h at 133344405f532bd54ff3629a77d4c4e062f01fdb.
 */
#define SYS_fork 2
#define SYS_execve 59
#define SYS_vfork 66

#endif
