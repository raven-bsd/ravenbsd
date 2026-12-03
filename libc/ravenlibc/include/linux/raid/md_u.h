/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the md driver control requests
 * used by raidautorun.  The request numbers are the published Linux ABI
 * facts; no UAPI text is copied.
 */
#ifndef _LINUX_RAID_MD_U_H
#define _LINUX_RAID_MD_U_H

#include <sys/ioctl.h>

#define MD_MAJOR	9

#define RAID_AUTORUN	_IO(MD_MAJOR, 0x14)

#endif /* _LINUX_RAID_MD_U_H */
