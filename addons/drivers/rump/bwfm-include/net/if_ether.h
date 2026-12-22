/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_NET_IF_ETHER_H_
#define _RUMP_BWFM_NET_IF_ETHER_H_

#include_next <net/if_ether.h>

#ifndef ETHERTYPE_PAE
#define ETHERTYPE_PAE	0x888e
#endif
#ifndef ETHER_IS_MULTICAST
#define ETHER_IS_MULTICAST(addr)	((*(addr) & 0x01) != 0)
#endif
#ifndef EVL_VLANOFTAG
#define EVL_VLANOFTAG(tag)	((tag) & 4095)
#define EVL_PRIOFTAG(tag)	(((tag) >> 13) & 7)
#endif

void ether_ifdetach(struct ifnet *);
char *ether_snprintf(char *, size_t, const uint8_t *);

#endif /* _RUMP_BWFM_NET_IF_ETHER_H_ */
