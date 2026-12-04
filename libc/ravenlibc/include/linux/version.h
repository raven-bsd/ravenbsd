/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header.  The version encoding is the
 * published Linux ABI formula; 6.1.0 is the compatibility level the RavenBSD
 * Linux personality declares for feature tests.  No UAPI text is copied.
 */
#ifndef _LINUX_VERSION_H
#define _LINUX_VERSION_H

#define LINUX_VERSION_CODE	0x060100
#define KERNEL_VERSION(a, b, c)	(((a) << 16) + ((b) << 8) + (c))

#endif /* _LINUX_VERSION_H */
