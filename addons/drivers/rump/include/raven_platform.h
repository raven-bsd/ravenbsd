/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RAVEN_RUMP_PLATFORM_H
#define RAVEN_RUMP_PLATFORM_H
#include <sys/bus.h>
struct rump_platform_device {
	struct rump_host_bar mmio;
	bus_dma_tag_t dmat;
	int phy;
	const char *phy_mode;
	uint8_t mac[6];
};
int rump_genet_main(int, char **);
int rump_platform_mac(uint8_t[6]);
#endif
