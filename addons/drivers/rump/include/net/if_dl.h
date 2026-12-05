/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Link-layer socket address.  The ethernet attachment stores the MAC here;
 * CLLADDR is the accessor the driver uses.
 */

#ifndef _RUMP_NET_IF_DL_H_
#define _RUMP_NET_IF_DL_H_

#include <rump_kpi.h>
#include <net/if.h>

#define AF_LINK		18
#define LLADDR(s)	((uint8_t *)((s)->sdl_data + (s)->sdl_nlen))

struct sockaddr_dl {
	uint8_t sdl_len;
	uint8_t sdl_family;
	uint16_t sdl_index;
	uint8_t sdl_type;
	uint8_t sdl_nlen;
	uint8_t sdl_alen;
	uint8_t sdl_slen;
	char sdl_data[24];
};

#define CLLADDR(s)	LLADDR(s)

#endif /* _RUMP_NET_IF_DL_H_ */
