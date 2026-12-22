/* SPDX-License-Identifier: BSD-3-Clause */
#ifndef RAVEN_GENET_MDIO_H
#define RAVEN_GENET_MDIO_H

#include <dev/ic/bcmgenetreg.h>
#include <dev/mii/brgphyreg.h>

struct rump_genet_status {
	uint16_t previous, current;
	unsigned retries, failures;
};

/* BCM GENET MDIO_CMD bit 28 (FreeBSD sys/arm64/broadcom/genet/
 * if_genetreg.h). NetBSD's read callback returns only the low 16 bits.
 * The host serializes MDIO, so the completion is stable until the next
 * command. Preserve valid latch-low reads, including a real link loss. */
static inline int
rump_genet_status_read(struct rump_genet_status *status,
    device_t dev, int phy, int reg, uint16_t *value,
    mii_readreg_t readreg)
{
	/* Only retry the status path. Do not replay reads of interrupt or
	 * indirect vendor registers with read-to-clear or auto-increment. */
	if (reg != MII_BMSR && reg != MII_BMCR && reg != BRGPHY_MII_AUXSTS &&
	    reg != MII_100T2SR && reg != MII_ANAR && reg != MII_ANLPAR)
		return readreg(dev, phy, reg, value);
	struct genet_softc *sc = device_private(dev);
	int error;
	for (int attempt = 0; attempt < 2; attempt++) {
		if (attempt)
			status->retries++;
		error = readreg(dev, phy, reg, value);
		if (error || !(bus_space_read_4(sc->sc_bst, sc->sc_bsh,
		    GENET_MDIO_CMD) & (1u << 28)))
			break;
		error = EIO;
	}
	/* brgphy's status routine consumes the output even on error. */
	if (error) {
		status->failures++;
		*value = reg == MII_BMCR ? BMCR_ISO : 0;
	}
	if (reg == MII_BMSR) {
		status->previous = status->current;
		status->current = *value;
	}
	return error;
}
#endif
