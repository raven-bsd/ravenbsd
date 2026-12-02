/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the SLIP/CSLIP/KISS line
 * disciplines.  The names and values are the published Linux ABI; no UAPI
 * text is copied.
 */
#ifndef _LINUX_IF_SLIP_H
#define _LINUX_IF_SLIP_H

#define SIOCDEVPRIVATE 0x89F0

#define SL_MODE_SLIP 0
#define SL_MODE_CSLIP 1
#define SL_MODE_KISS 4

#define SL_OPT_SIXBIT 2
#define SL_OPT_ADAPTIVE 8

#define SIOCSKEEPALIVE (SIOCDEVPRIVATE)
#define SIOCGKEEPALIVE (SIOCDEVPRIVATE + 1)
#define SIOCSOUTFILL (SIOCDEVPRIVATE + 2)
#define SIOCGOUTFILL (SIOCDEVPRIVATE + 3)
#define SIOCSLEASE (SIOCDEVPRIVATE + 4)
#define SIOCGLEASE (SIOCDEVPRIVATE + 5)

#endif /* _LINUX_IF_SLIP_H */
