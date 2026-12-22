/* SPDX-License-Identifier: BSD-3-Clause */
#ifndef RAVEN_GENET_MDIO_H
#define RAVEN_GENET_MDIO_H

#include <dev/ic/bcmgenetreg.h>

/* BCM GENET MDIO_CMD bit 28 (FreeBSD sys/arm64/broadcom/genet/
 * if_genetreg.h). NetBSD's read callback returns only the low 16 bits.
 * The host serializes MDIO, so the completion is stable until the next
 * command. Preserve valid latch-low reads, including a real link loss. */
static inline int
rump_genet_read(device_t dev, int phy, int reg, uint16_t *value,
    mii_readreg_t readreg)
{
	struct genet_softc *sc = device_private(dev);
	for (int attempt = 0; attempt < 2; attempt++) {
		int error = readreg(dev, phy, reg, value);
		if (error) {
			*value = 0;
			return error;
		}
		if (!(bus_space_read_4(sc->sc_bst, sc->sc_bsh,
		    GENET_MDIO_CMD) & (1u << 28)))
			return 0;
	}
	/* brgphy's status routine consumes the output even on error. */
	*value = 0;
	return EIO;
}
#endif
