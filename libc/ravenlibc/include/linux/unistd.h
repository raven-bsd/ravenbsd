/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header.  The Linux personality exposes the
 * syscall numbers through the RavenBSD <sys/syscall.h> table, which already
 * defines both __NR_* and SYS_*; this header keeps the traditional name
 * working.  No UAPI text is copied.
 */
#ifndef _LINUX_UNISTD_H
#define _LINUX_UNISTD_H

#include <sys/syscall.h>

#endif /* _LINUX_UNISTD_H */
