/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_platform.h>
#include <raven_host_syscall.h>
#include <raven_nic.h>
#include <sys/callout.h>
#include <sys/rndsource.h>
#include <sys/intr.h>
#include <sys/workqueue.h>
#include <net/if_ether.h>
#include <net/if_media.h>
#include <dev/mii/miivar.h>
#include <dev/mii/miidevs.h>
#include <dev/ic/bcmgenetvar.h>
#include <genet_mdio.h>
#include <fcntl.h>
#include <unistd.h>

static int attach_error;
extern struct cfdata rump_cfdata[];

/* One GENET per host. Capture the PHY's own samples without issuing extra
 * latch-clearing reads or changing the donor's autonegotiation policy. */
static mii_readreg_t driver_read;
static mii_writereg_t driver_write;
static mii_statchg_t driver_change;
static struct rump_genet_status status;

static void
copper_status(struct mii_softc *phy)
{
	rump_genet_copper_status(&status, phy);
}

static int
read_phy(device_t dev, int phy, int reg, uint16_t *value)
{
	return rump_genet_status_read(&status, dev, phy, reg, value, driver_read);
}

static int
write_phy(device_t dev, int phy, int reg, uint16_t value)
{
	return rump_genet_status_write(&status, dev, phy, reg, value, driver_write);
}

static void
phy_change(struct ifnet *ifp)
{
	struct genet_softc *sc = ifp->if_softc;
	struct mii_data *mii = &sc->sc_mii;
	if (rump_genet_speed_valid(mii))
		driver_change(ifp);
	rump_host_printf("%s: BMSR %04x/%04x media=%x status=%x MDIO retries=%u failures=%u\n",
	    ifp->if_xname, status.previous, status.current, mii->mii_media_active,
	    mii->mii_media_status, status.retries, status.failures);
	if (status.copper_status) {
		rump_host_printf("%s: BMCR=%04x GTCR-write=%04x resets=%u starts=%u AUX=%04x(%s) GTSR=%04x(%s) idle-errors=%u\n",
		    ifp->if_xname, status.bmcr, status.gtcr, status.resets,
		    status.starts, status.last_aux, status.aux_current ? "current" : "cached",
		    status.last_gtsr, status.gtsr_current ? "current" : "cached", status.idle_errors);
		rump_host_printf("%s: GTSR samples=%u local-rx-bad=%u remote-rx-bad=%u\n",
		    ifp->if_xname, status.gtsr_samples, status.local_rx_bad, status.remote_rx_bad);
		rump_host_printf("%s: pre-write misc=%04x clk=%04x shadow-errors=%u\n",
		    ifp->if_xname, status.misc, status.clock_ctl, status.shadow_errors);
	}
}

static int
genet_match(device_t parent, cfdata_t cf, void *aux)
{
	(void)parent;
	(void)cf;
	return aux != NULL;
}

static void
genet_platform_attach(device_t parent, device_t self, void *aux)
{
	struct rump_platform_device *platform = aux;
	struct genet_softc *sc = device_private(self);
	(void)parent;
	sc->sc_dev = self;
	sc->sc_dmat = platform->dmat;
	sc->sc_phy_id = platform->phy;
	if (strcmp(platform->phy_mode, "rgmii-rxid") == 0)
		sc->sc_phy_mode = GENET_PHY_MODE_RGMII_RXID;
	else if (strcmp(platform->phy_mode, "rgmii-txid") == 0)
		sc->sc_phy_mode = GENET_PHY_MODE_RGMII_TXID;
	else if (strcmp(platform->phy_mode, "rgmii-id") == 0)
		sc->sc_phy_mode = GENET_PHY_MODE_RGMII_ID;
	else if (strcmp(platform->phy_mode, "rgmii") == 0)
		sc->sc_phy_mode = GENET_PHY_MODE_RGMII;
	else {
		attach_error = EINVAL;
		return;
	}
	memcpy(self->dv_mac, platform->mac, 6);
	self->dv_has_mac = true;
	attach_error = bus_space_map(sc->sc_bst, 0, platform->mmio.size, 0,
	    &sc->sc_bsh);
	if (attach_error == 0)
		attach_error = genet_attach(sc);
	if (attach_error == 0) {
		driver_read = sc->sc_mii.mii_readreg;
		driver_change = sc->sc_mii.mii_statchg;
		sc->sc_mii.mii_readreg = read_phy;
		sc->sc_mii.mii_statchg = phy_change;
		struct mii_softc *phy = LIST_FIRST(&sc->sc_mii.mii_phys);
		if (phy && !LIST_NEXT(phy, mii_list) &&
		    phy->mii_mpd_oui == MII_OUI_BROADCOM4 &&
		    phy->mii_mpd_model == MII_MODEL_BROADCOM4_BCM54213PE) {
			rump_genet_watch_phy(&status, phy, copper_status);
			driver_write = sc->sc_mii.mii_writereg;
			sc->sc_mii.mii_writereg = write_phy;
		}
		attach_error = rump_host_intr_establish(genet_intr, sc);
	}
}

CFATTACH_DECL_NEW(genet, sizeof(struct genet_softc), genet_match,
    genet_platform_attach, NULL, NULL);

static const char *
argument(int argc, char **argv, const char *key)
{
	size_t n = strlen(key);
	for (int i = 1; i < argc; i++)
		if (strncmp(argv[i], key, n) == 0)
			return argv[i] + n;
	return NULL;
}

static int
number(int argc, char **argv, const char *key, unsigned long *out)
{
	const char *s = argument(argc, argv, key);
	char *end;
	if (s == NULL || *s < '0' || *s > '9')
		return EINVAL;
	errno = 0;
	*out = strtoul(s, &end, 10);
	return errno || *end != '\0' ? EINVAL : 0;
}

int
rump_genet_main(int argc, char **argv)
{
	struct rump_platform_device platform = {0};
	unsigned long mmio_size, dma_size, offset = 0, phy;
	struct {
		uint64_t bus, length;
		uint32_t flags, pad;
	} info;
	const char *slots = argument(argc, argv, "slots=");
	platform.phy_mode = argument(argc, argv, "phy_mode=");
	if (slots == NULL || strcmp(slots, "platform") ||
	    number(argc, argv, "bar_size=", &mmio_size) ||
	    number(argc, argv, "dma=", &dma_size) ||
	    number(argc, argv, "phy=", &phy) || phy > 31 ||
	    platform.phy_mode == NULL)
		return EINVAL;
	if (argument(argc, argv, "bar_offset=") &&
	    number(argc, argv, "bar_offset=", &offset))
		return EINVAL;
	if (offset >= 4096 || mmio_size < 0x10000 ||
	    mmio_size > 16 * 1024 * 1024 ||
	    dma_size < 1024 * 1024 || dma_size > 16 * 1024 * 1024 ||
	    dma_size % 4096)
		return EINVAL;
	if (rump_host_runtime_init())
		return EIO;
	platform.phy = phy;
	void *base = rump_host_map(3, roundup(mmio_size + offset, 4096), 1);
	if (base == NULL)
		return ENXIO;
	platform.mmio.base = (uint8_t *)base + offset;
	platform.mmio.size = mmio_size;
	if (raven_syscall2(RAVEN_SYSCALL_DMA_INFO, 4, (long)&info) < 0 ||
	    info.length != dma_size || info.bus > UINT64_MAX - info.length)
		return EINVAL;
	void *dma = rump_host_map(4, dma_size, 1);
	if (dma == NULL)
		return ENOMEM;
	rump_host_dma_configure(4, dma, dma_size, info.bus);
	int error = bus_dma_tag_create(NULL, 1, 0, 0, BUS_SPACE_MAXADDR,
	    NULL, NULL, dma_size, 128, dma_size, 0, NULL, NULL, &platform.dmat);
	if (error)
		return error;
	if (rump_host_trace)
		rump_host_printf("rump-host: GENET resources mmio=%lu dma=%lu bus=0x%lx phy=%lu mode=%s\n",
		    mmio_size, dma_size, (unsigned long)info.bus, phy, platform.phy_mode);
	/* Firmware's MAC is supplied by the existing platform service. */
	error = rump_platform_mac(platform.mac);
	if (error)
		return error;
	error = rump_host_attach_backend("genet", "platform", 0, 0, 0,
	    &platform.mmio, NULL, 0);
	if (error)
		return error;
	rump_host_set_irq_handle(5);
	config_init(rump_cfdata);
	device_t root = config_rootfound("mainbus", NULL);
	if (root == NULL || config_found(root, &platform, NULL,
	    CFARGS(.iattr = "platform")) == NULL || attach_error)
		return attach_error ? attach_error : ENXIO;
	return rump_nic_serve(platform.dmat, 4, dma_size, 5,
	    argument(argc, argv, "test=1") != NULL);
}
