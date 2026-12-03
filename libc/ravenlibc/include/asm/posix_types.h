/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the kernel-side POSIX type
 * names.  The widths are the published Linux ABI for a 64-bit target; no UAPI
 * text is copied.  The legacy device number is pointer-sized on x86-64 and
 * word-sized on the other 64-bit architectures, as the ABI specifies.
 */
#ifndef _ASM_POSIX_TYPES_H
#define _ASM_POSIX_TYPES_H

typedef long			__kernel_long_t;
typedef unsigned long		__kernel_ulong_t;
typedef __kernel_ulong_t	__kernel_ino_t;
typedef unsigned int		__kernel_mode_t;
typedef int			__kernel_pid_t;
typedef int			__kernel_ipc_pid_t;
typedef unsigned int		__kernel_uid_t;
typedef unsigned int		__kernel_gid_t;
typedef __kernel_long_t		__kernel_suseconds_t;
typedef int			__kernel_daddr_t;
typedef unsigned int		__kernel_uid32_t;
typedef unsigned int		__kernel_gid32_t;
typedef __kernel_uid_t		__kernel_old_uid_t;
typedef __kernel_gid_t		__kernel_old_gid_t;

#if defined(__x86_64__)
typedef unsigned long		__kernel_old_dev_t;
#else
typedef unsigned int		__kernel_old_dev_t;
#endif

typedef __kernel_ulong_t	__kernel_size_t;
typedef __kernel_long_t		__kernel_ssize_t;
typedef __kernel_long_t		__kernel_ptrdiff_t;
typedef struct {
	int val[2];
} __kernel_fsid_t;

typedef __kernel_long_t		__kernel_off_t;
typedef long long		__kernel_loff_t;
typedef __kernel_long_t		__kernel_old_time_t;
typedef __kernel_long_t		__kernel_time_t;
typedef long long		__kernel_time64_t;
typedef __kernel_long_t		__kernel_clock_t;
typedef int			__kernel_timer_t;
typedef int			__kernel_clockid_t;
typedef char *			__kernel_caddr_t;
typedef unsigned short		__kernel_uid16_t;
typedef unsigned short		__kernel_gid16_t;

#endif /* _ASM_POSIX_TYPES_H */
