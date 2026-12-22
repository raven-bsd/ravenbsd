/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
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
static uint16_t misc, clock_ctl, resolved = BRGPHY_RES_1000FD;
static unsigned bad_shadow, bad_select, commits;
static unsigned gtsr_reads;
static uint16_t gigabit_status = GTSR_LRS | GTSR_RRS | GTSR_LP_1000TFDX | 2;
static bool negotiating;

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
		if (negotiating && (reg == MII_BMCR || reg == MII_GTCR ||
		    reg == MII_ANAR || reg == BRGPHY_MII_IMR))
			return;
		/* Any reset, loopback, STARTNEG or advertisement write during
		 * the short outages in this test must fail the replay. */
		assert(reg == BRGPHY_MII_AUXCTL || reg == BRGPHY_MII_SHADOW_1C);
		uint16_t data = value;
		if (data & 0x8000) {
			commits++;
			if (reg == BRGPHY_MII_AUXCTL) {
				assert((data & 7) == 7);
				misc = data & 0x7ff8;
			} else {
				assert((data & 0x7c00) == 0x0c00);
				clock_ctl = data & 0x03ff;
			}
		} else
			assert(data == (reg == BRGPHY_MII_AUXCTL ? 0x7007 : 0x0c00));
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
	case BRGPHY_MII_AUXSTS: mdio = resolved; break;
	case MII_100T2SR: mdio = gigabit_status; gtsr_reads++; break;
	case BRGPHY_MII_AUXCTL:
	case BRGPHY_MII_SHADOW_1C:
		if (reg == bad_shadow)
			mdio = (1u << 28) | 0xffff;
		else
			mdio = reg == BRGPHY_MII_AUXCTL ? misc | 7 : clock_ctl | 0x0c00;
		break;
	default: abort();
	}
}
static int sample(device_t dev, int phy, int reg, uint16_t *value)
{
	assert(dev == &mac && phy == 1);
	return rump_genet_status_read(&samples, dev, phy, reg, value, genet_mii_readreg);
}
static int write_mdio(device_t dev, int phy, int reg, uint16_t value)
{
	assert(dev == &mac && phy == 1);
	if (bad_select && bad_select == reg && !(value & 0x8000))
		return ETIMEDOUT;
	return genet_mii_writereg(dev, phy, reg, value);
}
static int program(device_t dev, int phy, int reg, uint16_t value)
{
	return rump_genet_status_write(&samples, dev, phy, reg, value, write_mdio);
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
static void check_delays(struct mii_softc *phy)
{
	/* Independent register values: AUXCTL shadow 7 bit 8 is RX skew;
	 * bit 9 is forced Auto-MDIX. Shadow 1c:3 bit 9 is TX delay. */
	for (unsigned i = 0; i < 8; i++) {
		phy->mii_flags = (i & 1 ? MIIF_RXID : 0) | (i & 2 ? MIIF_TXID : 0);
		uint16_t initial = 0x0090 | (i & 4 ? 0x0200 : 0);
		misc = initial | (i & 1 ? 0 : 0x0100);
		clock_ctl = 0x0041 | (i & 2 ? 0 : 0x0200);
		brgphy_bcm54xx_clock_delay(phy);
		assert(misc == (initial | (i & 1 ? 0x0100 : 0)));
		assert(clock_ctl == (0x0041 | (i & 2 ? 0x0200 : 0)));
	}
}

static void check_failed_shadow(struct mii_softc *phy)
{
	unsigned before_errors = samples.shadow_errors;
	for (unsigned i = 0; i < 4; i++) {
		unsigned before = commits;
		unsigned reg = i & 1 ? BRGPHY_MII_SHADOW_1C : BRGPHY_MII_AUXCTL;
		bad_shadow = i < 2 ? reg : 0;
		bad_select = i >= 2 ? reg : 0;
		misc = 0x0090;
		clock_ctl = 0x0241;
		brgphy_bcm54xx_clock_delay(phy);
		assert(commits == before + 1);
		assert(i & 1 ? clock_ctl == 0x0241 : misc == 0x0090);
	}
	bad_shadow = bad_select = 0;
	assert(samples.shadow_errors == before_errors + 4);
}

static void replay_late_losses(struct ifnet *ifp)
{
	/* 7b40a4146 at 1699..2112 s. A down or 100BASE-TX sample
	 * must not report the last gigabit reading as current. */
	const unsigned down[] = {3,3,3,3,3,2,3,3,2,3,3,2,3,2};
	const uint16_t recovered[] = {
	    0x3800, 0x3800, 0x3800, 0x3800, 0x3882, 0x3800, 0x3882,
	    0x3800, 0x3800, 0x3882, 0x0800, 0x2882, 0x3800,
	};
	unsigned before = gtsr_reads, idle = samples.idle_errors;
	unsigned total = samples.gtsr_samples;
	unsigned local = samples.local_rx_bad, remote = samples.remote_rx_bad;
	unsigned resets = samples.resets, starts = samples.starts;
	for (unsigned i = 0; i < __arraycount(down); i++) {
		status = 0x7949;
		for (unsigned n = 0; n < down[i]; n++) {
			genet_tick(&sc);
			assert(ifp->if_link_state == LINK_STATE_DOWN);
			assert(!samples.aux_current && !samples.gtsr_current);
			assert(gtsr_reads == before + i);
		}
		status = 0x796d;
		bool gigabit = i < __arraycount(recovered);
		resolved = gigabit ? BRGPHY_RES_1000FD : BRGPHY_RES_100FD;
		if (gigabit)
			gigabit_status = recovered[i];
		genet_tick(&sc);
		assert(ifp->if_link_state == LINK_STATE_UP);
		assert(samples.aux_current && samples.gtsr_current == gigabit);
		assert(samples.last_gtsr == gigabit_status);
	}
	assert(ifp->if_baudrate == 100000000);
	assert(gtsr_reads == before + __arraycount(recovered));
	assert(samples.gtsr_samples == total + __arraycount(recovered));
	assert(samples.local_rx_bad == local + 1 && samples.remote_rx_bad == remote + 2);
	/* Only the four nonzero recovery samples are replayed. The physical
	 * total also includes samples between transitions. */
	assert(samples.idle_errors == idle + 4 * 0x82);
	assert(samples.resets == resets && samples.starts == starts);
	puts("GENET: 14 late losses, 13 gigabit samples, 100 Mb/s and no stale status passed");
}

static void replay_carrier(struct ifnet *ifp)
{
	/* 06fa686c9: down ticks per interval after first up. The last
	 * recovery resolved 100BASE-TX. BMSR/AUX are inputs, not predictions. */
	const unsigned down[] = {3, 2, 2, 2, 2, 2, 3, 2, 3, 3, 1};
	latch_low = 0; /* Both physical BMSR reads agreed. */
	status = 0x7949;
	negotiating = true;
	assert(mii_mediachg(&sc.sc_mii) == 0);
	negotiating = false;
	assert(samples.resets == 2 && samples.starts == 1);
	assert(samples.gtcr == (GTCR_ADV_1000TFDX | GTCR_ADV_1000THDX));
	assert(samples.bmcr == BMCR_AUTOEN);
	assert(misc == 0x0100 && clock_ctl == 0);
	unsigned idle_before = samples.idle_errors;
	status = 0x796d;
	genet_tick(&sc);
	unsigned before = writes;
	for (unsigned i = 0; i < __arraycount(down); i++) {
		assert(ifp->if_baudrate == 1000000000);
		genet_tick(&sc);
		status = 0x7949;
		for (unsigned n = 0; n < down[i]; n++) {
			genet_tick(&sc);
			assert(ifp->if_link_state == LINK_STATE_DOWN);
		}
		if (i + 1 == __arraycount(down))
			resolved = BRGPHY_RES_100FD;
		status = 0x796d;
		genet_tick(&sc);
		assert(ifp->if_link_state == LINK_STATE_UP);
		assert(misc == 0x0100 && clock_ctl == 0);
	}
	assert(ifp->if_baudrate == 100000000);
	assert(__SHIFTOUT(umac, GENET_UMAC_CMD_SPEED) == GENET_UMAC_CMD_SPEED_100);
	assert(writes - before == 8 * __arraycount(down));
	assert(samples.resets == 2 && samples.starts == 1);
	assert(samples.last_aux == BRGPHY_RES_100FD);
	assert(samples.last_gtsr == 0x3802 && samples.idle_errors - idle_before == 44);
	puts("GENET: 11 losses, 88 shadow writes, no BMCR or advertisement writes, 100 Mb/s recovery");
	replay_late_losses(ifp);
	status = 0x7949;
	for (int i = 1; i < MII_ANEGTICKS_GIGE; i++)
		genet_tick(&sc);
	negotiating = true;
	genet_tick(&sc);
	negotiating = false;
	assert(samples.resets == 3 && samples.starts == 2);
	puts("GENET: sustained down, one reset and negotiation restart at tick 10");
}
int main(void)
{
	struct ifnet *ifp = &sc.sc_ec.ec_if;
	struct mii_data *mii = &sc.sc_mii;
	struct ifmedia_entry media = {.ifm_media = IFM_ETHER | IFM_AUTO};
	struct brgphy_softc bsc = {.sc_mii = {.mii_pdata = mii, .mii_dev = &child, .mii_phy = 1,
	    .mii_funcs = &brgphy_copper_funcs, .mii_anegticks = MII_ANEGTICKS_GIGE,
	    .mii_capabilities = 0x7949,
	    .mii_mpd_oui = MII_OUI_BROADCOM4, .mii_mpd_model = MII_MODEL_BROADCOM4_BCM54213PE,
	    .mii_mpd_rev = 2, .mii_flags = MIIF_RXID}};
	child.dv_private = &bsc;
	sc.sc_phy_mode = GENET_PHY_MODE_RGMII_RXID;
	ifp->if_flags = IFF_UP;
	ifp->if_softc = &sc;
	mii->mii_media.ifm_lock = &sc.sc_lock;
	mii->mii_media.ifm_cur = &media;
	mii->mii_ifp = ifp;
	mii->mii_readreg = sample;
	mii->mii_writereg = program;
	mii->mii_statchg = change;
	LIST_INSERT_HEAD(&mii->mii_phys, &bsc.sc_mii, mii_list);
	rump_genet_watch_phy(&samples, &bsc.sc_mii, copper_status);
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
	replay_carrier(ifp);
	check_failed_shadow(&bsc.sc_mii);
	check_delays(&bsc.sc_mii);
	puts("GENET: donor tick, BCM54213PE, MDIO retry, latch-low, down/up and MAC speed passed");
	return 0;
}
