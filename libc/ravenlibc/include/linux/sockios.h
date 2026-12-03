/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the Linux socket ioctl names
 * that the personality tools include.  The values are the published Linux
 * ABI facts; no UAPI text is copied.
 */
#ifndef _LINUX_SOCKIOS_H
#define _LINUX_SOCKIOS_H

#ifndef SIOCSIFNAME
#define SIOCSIFNAME	0x8923
#endif
#ifndef SIOCDIFADDR
#define SIOCDIFADDR	0x8936
#endif
#ifndef SIOCSIFHWBROADCAST
#define SIOCSIFHWBROADCAST 0x8937
#endif
#ifndef SIOCGIFCOUNT
#define SIOCGIFCOUNT	0x8938
#endif
#ifndef SIOCETHTOOL
#define SIOCETHTOOL	0x8946
#endif
#ifndef SIOCGMIIPHY
#define SIOCGMIIPHY	0x8947
#endif
#ifndef SIOCGMIIREG
#define SIOCGMIIREG	0x8948
#endif
#ifndef SIOCSMIIREG
#define SIOCSMIIREG	0x8949
#endif
#ifndef SIOCWANDEV
#define SIOCWANDEV	0x894A
#endif

#ifndef SIOCBRADDBR
#define SIOCBRADDBR	0x89a0
#endif
#ifndef SIOCBRDELBR
#define SIOCBRDELBR	0x89a1
#endif
#ifndef SIOCBRADDIF
#define SIOCBRADDIF	0x89a2
#endif
#ifndef SIOCBRDELIF
#define SIOCBRDELIF	0x89a3
#endif

#endif /* _LINUX_SOCKIOS_H */
