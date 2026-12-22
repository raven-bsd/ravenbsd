/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Drive the production service loop with a deterministic clock and fake IRQ.
 */
#include <assert.h>
#include "../../addons/drivers/rump/src/nic.c"
#include <rump/rumpuser.h>

/* Exercise the staged NetBSD driver with a controlled register bank. */
#define bus_space_read_4(t, h, reg) reg_read(reg)
#define bus_space_write_4(t, h, reg, val) reg_write(reg, val)
static uint32_t reg_read(bus_size_t);
static void reg_write(bus_size_t, uint32_t);
#include <bcmgenet.c>
#include <brgphy.c>
#include <genet_mdio.h>
#undef bus_space_read_4
#undef bus_space_write_4

static uint8_t dma[1024 * 1024] __attribute__((aligned(4096)));
static struct ifnet interface;
struct ifnet *rump_host_ifnet = &interface;
static unsigned waits, signals, fired;
static bool signal_failed;
static unsigned link_wakes;
static unsigned link_reports;
static long tx_handle = -1;
static long next_handle = 16;
static uint64_t now;
static callout_t timer, later;

static struct genet_softc sc;
static struct device dev = {.dv_private = &sc};
static unsigned busy, sleeps, ticks, acks, freed, restarts, syncs;
static uint32_t pending_irq;
static unsigned clock_step, mdio_reads, mdio_failed;
static uint16_t mdio_data = 0x1234;
static uint16_t samples[2];
static unsigned sample_index, failed_reg, fail_count;
static bool rx_pending;
static unsigned hook_waits;
static struct mbuf packets[2];

void rumpuser_exit(int status) { (void)status; abort(); }
int rumpuser_malloc(size_t n, int align, void **p)
{
	(void)align;
	*p = malloc(n);
	return *p ? 0 : ENOMEM;
}
void rumpuser_mutex_enter(struct rumpuser_mtx *m) { (void)m; }
void rumpuser_mutex_exit(struct rumpuser_mtx *m) { (void)m; }
void rumpuser_mutex_owner(struct rumpuser_mtx *m, struct lwp **owner)
{
	(void)m;
	*owner = (struct lwp *)1;
}
u_int mii_phy_flowstatus(struct mii_softc *phy) { (void)phy; return 0; }
void rump_host_workqueue_run(void) {}
void rump_host_softint_run(void) {}
void if_schedule_deferred_start(struct ifnet *ifp)
{
	assert(ifp == &sc.sc_ec.ec_if && freed == 2);
	restarts++;
}
void m_freem(struct mbuf *m)
{
	assert(freed < 2 && m == &packets[freed]);
	freed++;
}
void rnd_add_uint32(krndsource_t *src, uint32_t n) { (void)src; assert(n == 2); }
struct mbuf *m_getcl(int a, int b, int c) { abort(); }
void m_adj(struct mbuf *m, int n) { abort(); }
int if_percpuq_enqueue(struct ifpercpuq *q, struct mbuf *m) { abort(); }
int ifq_enqueue(struct ifnet *ifp, struct mbuf *m) { (void)ifp; (void)m; abort(); }
struct mbuf *rump_m_getcl_tx(void) { abort(); }
const char *ether_sprintf(const uint8_t *mac) { (void)mac; return "02:00:00:00:00:01"; }
int rumpuser_clock_gettime(int clock, int64_t *sec, long *nsec)
{
	if (clock == RUMPUSER_CLOCK_ABSMONO)
		now += clock_step;
	*sec = now / 1000000;
	*nsec = now % 1000000 * 1000;
	return 0;
}

int rumpuser_clock_sleep(int clock, int64_t sec, long ns)
{
	assert(clock == RUMPUSER_CLOCK_RELWALL && sec == 0 && ns == 10000);
	assert(++sleeps <= 1000);
	now += ns / 1000;
	if (ticks == 1) {
		/* TX completes while the single-threaded host is asleep. */
		pending_irq = GENET_IRQ_TXDMA_DONE;
		now += 390;
	}
	return 0;
}

static uint32_t reg_read(bus_size_t reg)
{
	switch (reg) {
	case GENET_MDIO_CMD:
		if (mdio_failed)
			return (1u << 28) | 0xffff;
		if (!busy)
			return mdio_data;
		busy--;
		return GENET_MDIO_START_BUSY;
	case GENET_INTRL2_CPU_STAT: return pending_irq;
	case GENET_INTRL2_CPU_STAT_MASK: return 0;
	case GENET_TX_DMA_CONS_INDEX(GENET_DMA_DEFAULT_QUEUE): return 1;
	default: abort();
	}
}

static void reg_write(bus_size_t reg, uint32_t value)
{
	if (reg == GENET_MDIO_CMD) {
		assert(value & GENET_MDIO_START_BUSY);
		mdio_reads++;
		if (mdio_failed)
			mdio_failed--;
		return;
	}
	assert(reg == GENET_INTRL2_CPU_CLEAR && value == GENET_IRQ_TXDMA_DONE);
	pending_irq &= ~value;
}

void mii_tick(struct mii_data *mii)
{
	uint16_t value;
	assert(mii == &sc.sc_mii);
	ticks++;
	assert(genet_mii_readreg(&dev, 1, 2, &value) == 0 && value == 0x1234);
}

static int interrupt(void *arg)
{
	if (rx_pending) {
		static const uint8_t frame[64];
		rx_pending = false;
		rump_nic_input(frame, sizeof(frame));
		return 1;
	}
	return genet_intr(arg);
}

static int sample_read(device_t device, int phy, int reg, uint16_t *value)
{
	assert(device == &dev && phy == 1);
	if (fail_count && reg == failed_reg) {
		fail_count--;
		mdio_failed = 1;
		*value = 0xffff;
		return 0;
	}
	mdio_failed = 0;
	switch (reg) {
	case MII_BMSR:
		assert(sample_index < 2);
		*value = samples[sample_index++];
		break;
	case MII_BMCR: *value = BMCR_AUTOEN; break;
	case BRGPHY_MII_AUXSTS: *value = BRGPHY_RES_1000FD; break;
	case MII_100T2SR: *value = GTSR_MS_RES; break;
	default: abort();
	}
	return 0;
}

static struct rump_genet_status status;
static int sample_status(device_t device, int phy, int reg, uint16_t *value)
{
	return rump_genet_status_read(&status, device, phy, reg, value, sample_read);
}

static void copper_carrier(void)
{
	kmutex_t lock = {0};
	struct device child = {.dv_parent = &dev};
	struct mii_data *mii = &sc.sc_mii;
	struct mii_softc phy = {.mii_pdata = mii, .mii_dev = &child, .mii_phy = 1};
	mii->mii_media.ifm_lock = &lock;
	mii->mii_readreg = sample_status;
	const uint16_t up = BMSR_LINK | BMSR_ACOMP;
	/* Drive the unchanged BCM54213PE copper status routine, including a
	 * latch-low first read and a real loss immediately after recovery. */
	const uint16_t pairs[][2] = {{up,up},{0,up},{0,0},{0,up},{up,0}};
	for (unsigned i = 0; i < __arraycount(pairs); i++) {
		memcpy(samples, pairs[i], sizeof(samples));
		sample_index = 0;
		brgphy_copper_status(&phy);
		assert(sample_index == 2 && status.previous == samples[0]);
		assert(status.current == samples[1]);
		assert(!!(mii->mii_media_status & IFM_ACTIVE) == !!samples[1]);
		assert(rump_genet_speed_valid(mii) == !!samples[1]);
	}
	samples[0] = samples[1] = up;
	int regs[] = {MII_BMSR, MII_BMCR, BRGPHY_MII_AUXSTS, MII_100T2SR};
	for (unsigned i = 0; i < __arraycount(regs); i++) {
		sample_index = 0;
		failed_reg = regs[i];
		fail_count = 1;
		brgphy_copper_status(&phy);
		assert(!fail_count && status.retries == i + 1 && !status.failures);
		assert(mii->mii_media_status & IFM_ACTIVE);
		assert(mii->mii_media_active & IFM_ETH_MASTER);
	}
	failed_reg = MII_BMSR;
	fail_count = 4;
	brgphy_copper_status(&phy);
	assert(!fail_count && status.failures == 2);
	assert(!(mii->mii_media_status & IFM_ACTIVE));
	assert(!rump_genet_speed_valid(mii));
	for (int reg = 0; reg < 2; reg++) {
		failed_reg = reg ? MII_BMCR : BRGPHY_MII_AUXSTS;
		fail_count = 2;
		sample_index = 0;
		brgphy_copper_status(&phy);
		assert(!rump_genet_speed_valid(mii));
	}
	mii->mii_media_status = IFM_AVALID | IFM_ACTIVE;
	mii->mii_media_active = IFM_ETHER | IFM_NONE;
	assert(!rump_genet_speed_valid(mii));
	mii->mii_media_active = IFM_ETHER | IFM_10_T;
	assert(rump_genet_speed_valid(mii));
	memset(mii, 0, sizeof(*mii));
}

static void mdio_delay_preserves_earliest_callout(void)
{
	static struct rump_bus_dmamap maps[2];
	static bus_dma_segment_t segments[2];
	uint16_t value;
	/* No tick-sized sleep on a short MDIO poll, even across a second. */
	clock_step = 1;
	now = 999995;
	busy = 2;
	assert(genet_mii_readreg(&dev, 1, 2, &value) == 0);
	assert(!sleeps && now >= 1000015 && now <= 1000020);
	clock_step = 0;
	now = 0;
	mdio_reads = 0;
	mdio_failed = 2;
	/* Ignore stale payload on READ_FAILED; a valid down never gets retried. */
	assert(rump_genet_status_read(&status, &dev, 1, MII_BMSR, &value, genet_mii_readreg) == 0);
	assert(mdio_reads == 2 && value == 0x1234);
	mdio_data = 0;
	assert(rump_genet_status_read(&status, &dev, 1, MII_BMSR, &value, genet_mii_readreg) == 0);
	assert(mdio_reads == 3 && value == 0);
	mdio_failed = 3;
	assert(rump_genet_status_read(&status, &dev, 1, MII_BMSR, &value, genet_mii_readreg) == EIO);
	assert(mdio_reads == 5 && value == 0);
	mdio_failed = 0;
	mdio_data = 0x1234;
	assert(genet_mii_readreg(&dev, 1, 2, &value) == 0 && value == 0x1234);
	assert(genet_mii_writereg(&dev, 1, 2, value) == 0 && sleeps == 0);
	busy = 1001;
	assert(genet_mii_readreg(&dev, 1, 2, &value) == ETIMEDOUT);
	assert(sleeps == 1000 && now == 10000);
	busy = 1001;
	sleeps = 0;
	assert(genet_mii_writereg(&dev, 1, 2, value) == ETIMEDOUT);
	assert(sleeps == 1000 && now == 20000);

	/* Complete two packets across the 16-bit hardware index wrap. */
	sc.sc_tx.cidx = 0xffff;
	for (unsigned i = 0; i < 2; ++i) {
		struct genet_bufmap *b = &sc.sc_tx.buf_map[i ? 0 : 255];
		b->mbuf = &packets[i];
		b->map = &maps[i];
		segments[i] = (bus_dma_segment_t){0x100000 + i * 64, 64};
		maps[i].dm_segs = &segments[i];
		maps[i].dm_nsegs = 1;
		maps[i].dm_mapsize = 64;
	}
	sc.sc_if_flags = IFF_RUNNING;
	busy = 2;
	sleeps = 0;
	callout_init(&sc.sc_stat_ch, 0);
	callout_reset(&sc.sc_stat_ch, 16, genet_tick, &sc);
	rump_host_set_irq_handle(6);
	assert(rump_host_intr_establish(interrupt, &sc) == 0);
}

static void fire(void *arg)
{
	assert(arg == &timer);
	fired++;
	callout_stop(&later);
}
static int init(struct ifnet *ifp)
{
	(void)ifp;
	callout_init(&timer, 0);
	callout_init(&later, 0);
	callout_reset(&timer, 17, fire, &timer);
	callout_reset(&later, 23, fire, &later);
	return 0;
}
long raven_syscall1(long nr, long arg)
{
	(void)arg;
	if (nr == RAVEN_SYSCALL_EVQ_CREATE || nr == RAVEN_SYSCALL_EVENT_CREATE)
		return next_handle++;
	assert(nr == RAVEN_SYSCALL_IRQ_ACK && arg == 6 && !pending_irq && !rx_pending);
	acks++;
	return 0;
}
long raven_syscall2(long nr, long arg, long value)
{
	if (nr == RAVEN_SYSCALL_IRQ_WAIT) {
		assert(arg == 6 && value == 1);
		if (pending_irq) {
			assert(now == 36800 && acks == 1);
			return 1;
		}
		return rx_pending;
	}
	if (nr == RAVEN_SYSCALL_DMA_INFO) {
		uint64_t info[2] = {0x100000, sizeof(dma)};
		memcpy((void *)value, info, sizeof(info));
		return 0;
	}
	assert(nr == RAVEN_SYSCALL_EVENT_SIGNAL && arg != tx_handle);
	if (arg == link_event)
		return ++link_wakes == 1 ? -EINTR : 0;
	if (!signal_failed) {
		signal_failed = true;
		return -EINTR;
	}
	signals++;
	return 0;
}
long raven_syscall6(long nr, long a, long b, long c, long d, long e, long f)
{
	(void)a; (void)f;
	if (nr == RAVEN_SYSCALL_SYSTEM_LOG) {
		static const char expected[] =
		    "rump-host: ring rx=8/0 tx=1/1 drops=1 bad=1 fault=0\n";
		if (c == sizeof(expected) - 1 && !memcmp((void *)b, expected, c))
			link_reports++;
		return c;
	}
	if (nr == RAVEN_SYSCALL_DMA_SYNC) {
		assert(a == 4 && b == syncs * 64 && c == 64 && d == 3);
		syncs++;
		return 0;
	}
	if (nr == RAVEN_SYSCALL_SCHEME_REGISTER)
		return next_handle++;
	if (nr == RAVEN_SYSCALL_EVQ_CTL) {
		if (e == 3) {
			assert(d == 8);
			tx_handle = c;
		}
		return 0;
	}
	assert(nr == RAVEN_SYSCALL_EVQ_WAIT && c == 1);
	if (irq_hook != NULL) {
		uint64_t irq_cookie = 2;
		assert(++hook_waits == 1);
		memcpy((void *)b, &irq_cookie, sizeof(irq_cookie));
		return 1;
	}
	struct raven_nic_header *h = (void *)ring.memory;
	struct raven_nic_desc *tx = (void *)(ring.memory + sizeof(*h) +
	    h->rx_count * sizeof(*tx));
	uint64_t cookie;
	switch (waits++) {
	case 0:
		assert(d == 16000000 && acks == 1);
		now += 16000;
		return 0;
	case 1:
		assert(ticks == 1 && sleeps == 2 && pending_irq);
		assert(d == 200000 && now == 36800 && !fired);
		cookie = 2;
		break;
	case 2:
		assert(!pending_irq && acks == 2 && rump_host_interrupts() == 1);
		assert(sc.sc_tx.cidx == 1 && sc.sc_ec.ec_if.if_opackets == 2);
		assert(syncs == 2 && freed == 2 && restarts == 1 && d == 200000);
		now += 200;
		started = true;
		return 0;
	case 3:
		assert(fired == 1 && d == 1000000); /* legacy client */
		assert(tx_handle >= 0);
		cookie = 3; /* client signals TX */
		break;
	case 4:
		assert(d >= 50000000 && d <= 1000000000 && signals == 0);
		rx_pending = true;
		cookie = 2;
		break;
	case 5:
		/* A failed RX wake must be retried before the 250ms watchdog. */
		assert(signal_failed && signals == 0 && d <= 1000000);
		now += 1000;
		return 0;
	case 6:
		assert(signals == 1 && ring.rx_prod == 1 && acks == 3);
		/* Simulate a full private TX queue: leave a valid descriptor
		 * pending until the next retry. */
		*tx = (struct raven_nic_desc){18432, 64, 3};
		h->tx_prod = 1;
		return -EINTR;
	case 7:
		assert(d == 1000000 && signals == 1 && ring.tx_cons == 0);
		/* Discard a malformed descriptor and report new TX space. */
		tx->addr++;
		return 0;
	case 8:
		assert(waits == 9 && d == 250000000 && signals == 2);
		assert(ring.tx_bad == 1 && ring.tx_cons == 1);
		/* Deliver seven more RX frames and one overflow. Full-ring
		 * loss must be visible independently of protocol drops. */
		for (int i = 0; i < RUMP_NIC_RING_COUNT; i++)
			rump_nic_input((uint8_t[64]){0}, 64);
		assert(ring.rx_prod == 8 && ring.rx_drops == 1);
		interface.if_link_state = LINK_STATE_DOWN;
		return 0;
	case 9:
		assert(link_wakes == 1 && d == 1000000 && link_reports == 0);
		assert(signals == 3);
		return 0;
	case 10:
		assert(link_wakes == 2 && d == 250000000);
		assert(link_reports == 1);
		return 0;
	case 11:
		assert(link_wakes == 2 && d == 250000000);
		interface.if_link_state = LINK_STATE_UP;
		return 0;
	default:
		assert(link_wakes == 3 && signals == 3 && d == 250000000);
		assert(link_reports == 2);
		return -EIO;
	}
	memcpy((void *)b, &cookie, sizeof(cookie));
	return 1;
}

static int failed_irq(void *ctx)
{
	assert(ctx == &interface);
	return ENXIO;
}

int main(void)
{
	interface.if_init = init;
	rump_host_dma_configure(4, dma, sizeof(dma), 0x100000);
	copper_carrier();
	mdio_delay_preserves_earliest_callout();
	assert(rump_nic_serve(NULL, 4, sizeof(dma), 6, false) == EIO);
	assert(waits == 13 && ticks == 1 && sleeps == 2);
	assert(rump_host_callout_wait_ns(1000000000) == 998800000);
	now += 998800;
	rump_host_callout_run();
	assert(ticks == 2 && callout_pending(&sc.sc_stat_ch));
	sc.sc_if_flags = 0;
	now += 1000000;
	rump_host_callout_run();
	assert(ticks == 3 && !callout_pending(&sc.sc_stat_ch) && sleeps == 2);
	/* A failed owner cannot clear its level; propagate the failure before
	 * returning to the same ready EVQ registration. */
	rump_nic_set_irq_hook(failed_irq, &interface);
	assert(rump_nic_serve_mem(4, dma, sizeof(dma), 6, "wlan", false) == ENXIO);
	assert(hook_waits == 1);
	puts("GENET: MDIO, PHY cadence, earliest callout, IRQ and TX wrap passed");
	puts("nic wait: timers, legacy TX, notified TX, RX and idle passed");
	return 0;
}
