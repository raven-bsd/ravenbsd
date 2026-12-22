/* SPDX-License-Identifier: BSD-3-Clause */
#ifndef RAVEN_GENET_MDIO_H
#define RAVEN_GENET_MDIO_H

#include <dev/ic/bcmgenetreg.h>
#include <dev/mii/brgphyreg.h>

struct rump_genet_status {
	uint16_t previous, current;
	unsigned retries, failures;
	bool bmsr_failed, missed;
	struct mii_phy_funcs funcs;
	void (*copper_status)(struct mii_softc *);
};

/* The donor reads BMSR twice (latch low) and ignores MDIO errors. Keep
 * one missing observation from becoming a spurious link transition and
 * PHY delay rewrite. A second miss reports unknown. A successful current
 * sample, including link down, always takes effect immediately. */
static inline void
rump_genet_copper_status(struct rump_genet_status *status, struct mii_softc *phy)
{
	struct mii_data *mii = phy->mii_pdata;
	status->copper_status(phy);
	if (!status->bmsr_failed) {
		status->missed = false;
		return;
	}
	if (!status->missed && (phy->mii_media_status & IFM_AVALID)) {
		mii->mii_media_status = phy->mii_media_status;
		mii->mii_media_active = phy->mii_media_active;
	} else {
		mii->mii_media_status = 0;
		mii->mii_media_active = IFM_ETHER | IFM_NONE;
	}
	status->missed = true;
}

static inline void
rump_genet_watch_phy(struct rump_genet_status *status, struct mii_softc *phy,
    void (*sample)(struct mii_softc *))
{
	status->funcs = *phy->mii_funcs;
	status->copper_status = status->funcs.pf_status;
	status->funcs.pf_status = sample;
	phy->mii_funcs = &status->funcs;
}

/* genet_update_link maps an unrecognised medium (including IFM_NONE)
 * to 10 Mb/s. Do not reprogram the MAC during autonegotiation or after
 * a failed PHY sample. Link state reporting remains with mii_physubr. */
static inline bool
rump_genet_speed_valid(const struct mii_data *mii)
{
	const int up = IFM_AVALID | IFM_ACTIVE;
	if ((mii->mii_media_status & up) != up)
		return false;
	switch (IFM_SUBTYPE(mii->mii_media_active)) {
	case IFM_10_T:
	case IFM_100_TX:
	case IFM_1000_T:
	case IFM_1000_SX:
		return true;
	default:
		return false;
	}
}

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
		status->bmsr_failed = error != 0;
		status->previous = status->current;
		status->current = *value;
	}
	return error;
}
#endif
