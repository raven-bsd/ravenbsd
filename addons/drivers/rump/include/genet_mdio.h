/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
#ifndef RAVEN_GENET_MDIO_H
#define RAVEN_GENET_MDIO_H

#include <dev/ic/bcmgenetreg.h>
#include <dev/mii/brgphyreg.h>

struct rump_genet_status {
	uint16_t previous, current;
	unsigned retries, failures;
	uint16_t bmcr, gtcr, last_aux, last_gtsr;
	unsigned resets, starts, idle_errors;
	unsigned gtsr_samples, local_rx_bad, remote_rx_bad;
	bool aux_current, gtsr_current;
	int selected, sampled;
	uint16_t misc, clock_ctl;
	unsigned shadow_errors;
	bool bmsr_failed, missed;
	struct mii_phy_funcs funcs;
	void (*copper_status)(struct mii_softc *);
};

/* BCM54213PE clock delay is two indirect read/modify/write operations.
 * The donor ignores errors at every step. Only allow a commit following
 * a successful selection and read of the same shadow. MDIO is serialized
 * by the MII lock. No additional PHY reads (in particular, no extra
 * latch-low or clear-on-read samples) are needed. */
static inline bool
rump_genet_shadow(int reg)
{
	return reg == BRGPHY_MII_AUXCTL || reg == BRGPHY_MII_SHADOW_1C;
}

static inline int
rump_genet_status_write(struct rump_genet_status *status, device_t dev,
    int phy, int reg, uint16_t value, mii_writereg_t writereg)
{
	bool shadow = rump_genet_shadow(reg);
	bool commit = shadow && (value & 0x8000);
	int sampled = status->sampled;
	status->selected = status->sampled = 0;
	if (commit && sampled != reg)
		return EIO;
	int error = writereg(dev, phy, reg, value);
	if (error) {
		status->failures++;
		if (shadow)
			status->shadow_errors++;
		return error;
	}
	if (shadow && !commit)
		status->selected = reg;
	if (reg == MII_BMCR) {
		if (value & BMCR_RESET)
			status->resets++;
		if (value & BMCR_STARTNEG)
			status->starts++;
	} else if (reg == MII_GTCR)
		status->gtcr = value;
	return 0;
}

/* The donor reads BMSR twice (latch low) and ignores MDIO errors. Keep
 * one missing observation from becoming a spurious link transition and
 * PHY delay rewrite. A second miss reports unknown. A successful current
 * sample, including link down, always takes effect immediately. */
static inline void
rump_genet_copper_status(struct rump_genet_status *status, struct mii_softc *phy)
{
	struct mii_data *mii = phy->mii_pdata;
	/* brgphy_copper_status skips AUX during negotiation and GTSR
	 * for non-gigabit media. Keep history separate from this sample. */
	status->aux_current = status->gtsr_current = false;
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
	bool shadow = status->copper_status && rump_genet_shadow(reg);
	bool retry = reg == MII_BMSR || reg == MII_BMCR || reg == BRGPHY_MII_AUXSTS ||
	    reg == MII_100T2SR || reg == MII_ANAR || reg == MII_ANLPAR;
	int selected = status->selected;
	status->selected = status->sampled = 0;
	if (shadow && selected != reg) {
		*value = 0;
		return EIO;
	}
	if (!shadow && !retry)
		return readreg(dev, phy, reg, value);
	struct genet_softc *sc = device_private(dev);
	int error;
	for (int attempt = 0; attempt < (retry ? 2 : 1); attempt++) {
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
		if (shadow)
			status->shadow_errors++;
		*value = reg == MII_BMCR ? BMCR_ISO : 0;
	} else if (shadow) {
		status->sampled = reg;
		if (reg == BRGPHY_MII_AUXCTL)
			status->misc = *value;
		else
			status->clock_ctl = *value;
	} else if (reg == MII_BMCR)
		status->bmcr = *value;
	else if (reg == BRGPHY_MII_AUXSTS) {
		status->aux_current = true;
		status->last_aux = *value;
	} else if (reg == MII_GTSR) {
		status->gtsr_current = true;
		status->gtsr_samples++;
		status->local_rx_bad += (*value & GTSR_LRS) == 0;
		status->remote_rx_bad += (*value & GTSR_RRS) == 0;
		status->last_gtsr = *value;
		status->idle_errors += *value & GTSR_IDLE_ERR;
	}
	if (reg == MII_BMSR) {
		status->bmsr_failed = error != 0;
		status->previous = status->current;
		status->current = *value;
	}
	return error;
}
#endif
