/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_NETINET_IP_H_
#define _RUMP_BWFM_NETINET_IP_H_
#include <rump_kpi.h>
struct ip {
	uint8_t ip_vhl;
	uint8_t ip_tos;
	uint16_t ip_len;
};
#endif
