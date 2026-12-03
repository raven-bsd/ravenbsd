/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the Linux interface names that
 * the personality tools include.  The BSD <net/if.h> is the interface record
 * on this target; the Linux-only flags are added for source compatibility and
 * do not change the pinned 32-byte `struct ifreq`.
 */
#ifndef _LINUX_IF_H
#define _LINUX_IF_H

#include <net/if.h>

#define IFALIASZ	256
#define ALTIFNAMSIZ	128

#ifndef IFF_NOTRAILERS
#define IFF_NOTRAILERS	0x20
#endif
#ifndef IFF_MASTER
#define IFF_MASTER	0x400
#endif
#ifndef IFF_SLAVE
#define IFF_SLAVE	0x800
#endif
#ifndef IFF_PORTSEL
#define IFF_PORTSEL	0x2000
#endif
#ifndef IFF_AUTOMEDIA
#define IFF_AUTOMEDIA	0x4000
#endif
#ifndef IFF_DYNAMIC
#define IFF_DYNAMIC	0x8000
#endif
#ifndef IFF_LOWER_UP
#define IFF_LOWER_UP	0x10000
#endif
#ifndef IFF_DORMANT
#define IFF_DORMANT	0x20000
#endif
#ifndef IFF_ECHO
#define IFF_ECHO	0x40000
#endif

#endif /* _LINUX_IF_H */
