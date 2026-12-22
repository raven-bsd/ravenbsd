/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
#ifndef RAVEN_GENET_PHY_H
#define RAVEN_GENET_PHY_H

#include <dev/mii/brgphyreg.h>

/* BCM54213PE, AUXCTL 0x18 shadow 7: RXC skew is bit 8. Bit 9
 * forces Auto-MDIX. Only the separate TX clock shadow (0x1c:3)
 * uses bit 9 for delay. See Raspberry Pi Linux ab4372076bb8,
 * include/linux/brcmphy.h, and U-Boot v2025.10 drivers/net/phy/broadcom.c.
 * The staged NetBSD brgphy.c uses this mask only for BCM54213PE. */
#if BRGPHY_AUXCTL_MISC_RGMII_SKEW_EN != 0x0200 && BRGPHY_AUXCTL_MISC_RGMII_SKEW_EN != 0x0100
#error "Review updated BCM54213PE register definitions"
#endif
#undef BRGPHY_AUXCTL_MISC_RGMII_SKEW_EN
#define BRGPHY_AUXCTL_MISC_RGMII_SKEW_EN 0x0100

#endif
