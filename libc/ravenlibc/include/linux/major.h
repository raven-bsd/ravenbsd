/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the fixed block-device major
 * numbers the partition tools use.  The numbers are the published Linux ABI
 * facts; no UAPI text is copied.
 */
#ifndef _LINUX_MAJOR_H
#define _LINUX_MAJOR_H

#define FLOPPY_MAJOR	2

#define IDE0_MAJOR	3
#define HD_MAJOR	IDE0_MAJOR
#define IDE1_MAJOR	22
#define IDE2_MAJOR	33
#define IDE3_MAJOR	34
#define IDE4_MAJOR	56
#define IDE5_MAJOR	57
#define IDE6_MAJOR	88
#define IDE7_MAJOR	89
#define IDE8_MAJOR	90
#define IDE9_MAJOR	91

#define MD_MAJOR	9

#endif /* _LINUX_MAJOR_H */
