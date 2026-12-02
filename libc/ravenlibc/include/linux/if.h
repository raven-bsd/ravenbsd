/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the Linux interface names that
 * the personality tools include.  The BSD <net/if.h> is the real interface
 * record on this target; the Linux-only map record is provided for source
 * compatibility and is not part of the 32-byte BSD `struct ifreq`.
 */
#ifndef _LINUX_IF_H
#define _LINUX_IF_H

#include <net/if.h>

struct ifmap {
	unsigned long mem_start;
	unsigned long mem_end;
	unsigned short base_addr;
	unsigned char irq;
	unsigned char dma;
	unsigned char port;
};

#endif /* _LINUX_IF_H */
