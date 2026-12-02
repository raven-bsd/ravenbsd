/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the Linux socket ioctl names.
 * It exposes the `asm/sockios.h` block and the device/PHY requests that only
 * the Linux personality names, with the published ABI values; no UAPI text is
 * copied.
 */
#ifndef _LINUX_SOCKIOS_H
#define _LINUX_SOCKIOS_H

#include <asm/sockios.h>
#include <linux/if_bridge.h>

#define SIOCETHTOOL	0x8946
#define SIOCGMIIPHY	0x8947
#define SIOCGMIIREG	0x8948
#define SIOCSMIIREG	0x8949
#define SIOCWANDEV	0x894A

#define SIOCDIFADDR	0x8936
#define SIOCSIFHWBROADCAST 0x8937
#define SIOCGIFCOUNT	0x8938

#endif /* _LINUX_SOCKIOS_H */
