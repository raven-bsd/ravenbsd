/* SPDX-License-Identifier: BSD-3-Clause
 * Run the actual BCM54213PE tick and status callbacks through if_link_state_change.
 * The register bank and clock are the hardware boundary.
 */
#include <assert.h>
#include <rump_kpi.h>
#include <rump/rumpuser.h>
#include <raven_host_syscall.h>
#define bus_space_read_4(t,h,r) read_reg(r)
#define bus_space_write_4(t,h,r,v) write_reg(r,v)
static uint32_t read_reg(bus_size_t);
static void write_reg(bus_size_t, uint32_t);
#include <bcmgenet.c>
#include <brgphy.c>
#include <genet_mdio.h>

static struct genet_softc sc;
static struct device mac = {.dv_private = &sc};
static struct device child = {.dv_parent = &mac};
static struct rump_genet_status samples;
static unsigned reads, mac_changes, latch_low, failed_reads, writes;
static uint32_t umac, mdio;
static uint16_t status;

void rumpuser_exit(int status) { (void)status; abort(); }
void rumpuser_mutex_enter(struct rumpuser_mtx *m) { (void)m; }
void rumpuser_mutex_exit(struct rumpuser_mtx *m) { (void)m; }
int rumpuser_mutex_tryenter(struct rumpuser_mtx *m) { abort(); }
void rumpuser_cv_wait(struct rumpuser_cv *cv, struct rumpuser_mtx *m) { abort(); }
void rumpuser_mutex_owner(struct rumpuser_mtx *m, struct lwp **p)
{
	(void)m;
	*p = (struct lwp *)1;
}
int rumpuser_clock_sleep(int id, int64_t s, long ns) { abort(); }
int rumpuser_clock_gettime(int id, int64_t *s, long *ns)
{
	*s = 0;
	*ns = 0;
	return 0;
}
long raven_syscall6(long n, long a, long b, long c, long d, long e, long f)
{
	assert(n == RAVEN_SYSCALL_SYSTEM_LOG);
	return c;
}
static uint32_t read_reg(bus_size_t r)
{
	switch (r) {
	case GENET_EXT_RGMII_OOB_CTRL: return 0;
	case GENET_UMAC_CMD: return umac;
	case GENET_MDIO_CMD: return mdio;
	default: abort();
	}
}
static void write_reg(bus_size_t r, uint32_t value)
{
	if (r == GENET_EXT_RGMII_OOB_CTRL)
		return;
	if (r == GENET_UMAC_CMD) {
		umac = value;
		mac_changes++;
		return;
	}
	assert(r == GENET_MDIO_CMD);
	mdio = 0;
	int reg = __SHIFTOUT(value, GENET_MDIO_REG);
	if ((value & GENET_MDIO_READ) == 0) {
		assert(reg == BRGPHY_MII_AUXCTL || reg == BRGPHY_MII_SHADOW_1C);
		writes++;
		return;
	}
	switch (reg) {
	case MII_BMSR:
		if (failed_reads) {
			failed_reads--;
			mdio = (1u << 28) | 0xffff;
		} else {
			mdio = latch_low && reads % 2 == 0 ? 0 : status;
			reads++;
		}
		break;
	case MII_BMCR: mdio = BMCR_AUTOEN; break;
	case BRGPHY_MII_AUXSTS: mdio = BRGPHY_RES_1000FD; break;
	case MII_100T2SR: mdio = GTSR_MS_RES; break;
	case BRGPHY_MII_AUXCTL:
	case BRGPHY_MII_SHADOW_1C: break;
	default: abort();
	}
}
static int sample(device_t dev, int phy, int reg, uint16_t *value)
{
	assert(dev == &mac && phy == 1);
	return rump_genet_status_read(&samples, dev, phy, reg, value, genet_mii_readreg);
}
static void copper_status(struct mii_softc *phy)
{
	rump_genet_copper_status(&samples, phy);
}
static void change(struct ifnet *ifp)
{
	if (rump_genet_speed_valid(&sc.sc_mii))
		genet_mii_statchg(ifp);
}
int main(void)
{
	struct ifnet *ifp = &sc.sc_ec.ec_if;
	struct mii_data *mii = &sc.sc_mii;
	struct ifmedia_entry media = {.ifm_media = IFM_ETHER | IFM_AUTO};
	struct mii_softc phy = {.mii_pdata = mii, .mii_dev = &child, .mii_phy = 1,
	    .mii_funcs = &brgphy_copper_funcs, .mii_anegticks = 10,
	    .mii_mpd_oui = MII_OUI_BROADCOM4, .mii_mpd_model = MII_MODEL_BROADCOM4_BCM54213PE,
	    .mii_mpd_rev = 2, .mii_flags = MIIF_RXID};
	ifp->if_flags = IFF_UP;
	ifp->if_softc = &sc;
	mii->mii_media.ifm_lock = &sc.sc_lock;
	mii->mii_media.ifm_cur = &media;
	mii->mii_ifp = ifp;
	mii->mii_readreg = sample;
	mii->mii_writereg = genet_mii_writereg;
	mii->mii_statchg = change;
	LIST_INSERT_HEAD(&mii->mii_phys, &phy, mii_list);
	rump_genet_watch_phy(&samples, &phy, copper_status);
	status = BMSR_LINK | BMSR_ACOMP;
	genet_tick(&sc);
	assert(reads == 4 && mac_changes == 1 && writes == 4);
	assert(ifp->if_link_state == LINK_STATE_UP && ifp->if_baudrate == 1000000000);
	uint32_t gigabit = umac;
	latch_low = 1;
	failed_reads = 1;
	genet_tick(&sc);
	assert(samples.retries == 1 && samples.previous == 0 && samples.current == status);
	assert(reads == 8 && ifp->if_link_state == LINK_STATE_UP && mac_changes == 1);
	status = 0;
	genet_tick(&sc);
	assert(reads == 12 && ifp->if_link_state == LINK_STATE_DOWN && writes == 8);
	assert(umac == gigabit && mac_changes == 1);
	status = BMSR_LINK | BMSR_ACOMP;
	genet_tick(&sc);
	assert(reads == 16 && ifp->if_link_state == LINK_STATE_UP && writes == 12);
	assert(umac == gigabit && mac_changes == 2);
	/* All four BMSR reads and their retries failed. The MDIO controller
	 * supplied no carrier observation. Don't publish a cable pull. */
	failed_reads = 8;
	genet_tick(&sc);
	assert(!failed_reads && samples.failures == 4);
	assert(ifp->if_link_state == LINK_STATE_UP && writes == 12);
	failed_reads = 8;
	genet_tick(&sc);
	assert(ifp->if_link_state == LINK_STATE_UNKNOWN && mac_changes == 2);
	genet_tick(&sc);
	assert(ifp->if_link_state == LINK_STATE_UP && mac_changes == 3);
	failed_reads = 8;
	genet_tick(&sc);
	status = 0;
	genet_tick(&sc);
	assert(ifp->if_link_state == LINK_STATE_DOWN && mac_changes == 3);
	puts("GENET: donor tick, BCM54213PE, MDIO retry, latch-low, down/up and MAC speed passed");
	return 0;
}
