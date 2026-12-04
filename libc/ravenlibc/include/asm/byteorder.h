/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the x86-64 byte order. The
 * values are the published Linux ABI; no UAPI text is copied.
 */
#ifndef _ASM_BYTEORDER_H
#define _ASM_BYTEORDER_H

#define __LITTLE_ENDIAN 1234
#define __BIG_ENDIAN 4321
#define __PDP_ENDIAN 3412
#define __BYTE_ORDER __LITTLE_ENDIAN
#define __LITTLE_ENDIAN_BITFIELD 1

#endif /* _ASM_BYTEORDER_H */
