/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Glue between RavenBSD's rump driver host, the verified Rust SDIO owner and
 * Cypress firmware verifier (addons/drivers/rump/sdio-owner), live DTB board
 * identity, explicit regulatory policy and the unmodified NetBSD bwfm +
 * bwfm_sdio + net80211 stack.
 */
#include "../include/raven_bwfm.h"
#include <raven_host_syscall.h>
#include <raven_nic.h>
#include <raven_nic_ring.h>
#include <raven_sdmmc.h>
#include <sys/param.h>
#include <sys/systm.h>
#include <sys/endian.h>
#include <sys/device.h>
#include <net/if.h>
#include <net/if_ether.h>
#include <net/if_media.h>
#include <net80211/ieee80211_var.h>
#include <dev/firmload.h>
#include <dev/fdt/fdtvar.h>
#include <dev/ofw/openfirm.h>
#include <dev/ic/bwfmreg.h>
#include <dev/ic/bwfmvar.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

extern int bwfm_fwvar_var_set_data(struct bwfm_softc *, const char *, void *, size_t);
extern int bwfm_fwvar_var_get_data(struct bwfm_softc *, const char *, void *, size_t);
extern struct cfdata rump_cfdata[];
extern struct cfdriver sdmmc_cd;

/* Rust C ABI from addons/drivers/rump/sdio-owner (reusing raven-pi4). */
struct raven_sdio_owner_info {
	uint16_t rca;
	uint16_t max_block_size;
	size_t count;
	uint32_t rate_hz;
	uint32_t chip;
	uint8_t rev;
	uint16_t product;
	struct raven_sdio_function functions[8];
};

struct raven_wifi_names {
	const uint8_t *code;
	size_t code_len;
	const uint8_t *nvram;
	size_t nvram_len;
	const uint8_t *clm;
	size_t clm_len;
	const uint8_t *directory;
	size_t directory_len;
};

extern int raven_sdio_owner_open(void *ctx,
    int (*read_reg)(void *, size_t, uint32_t *),
    int (*write_reg)(void *, size_t, uint32_t, uint8_t),
    uint64_t (*now_ms)(void *),
    int (*delay_us)(void *, uint32_t),
    uint32_t base_hz, struct raven_sdio_owner_info *info);
extern int raven_sdio_owner_exec(uint16_t opcode, uint32_t arg,
    uint16_t block_size, uint8_t *data, size_t len, uint32_t *resp);
extern int raven_sdio_owner_set_irq(int enable);
extern void raven_sdio_owner_close(void);
extern int raven_sdio_owner_wifi_names(uint32_t chip, uint8_t rev,
    const char *board, struct raven_wifi_names *out);
extern int raven_sdio_owner_verify_firmware(uint32_t chip, uint8_t rev,
    const char *board, const uint8_t *sums, size_t sums_len,
    const uint8_t *code, size_t code_len, const uint8_t *nvram, size_t nvram_len,
    const uint8_t *clm, size_t clm_len);

/* ---------------------------------------------------------------------- */
/* Live board compatible (FDT/OFW)                                         */
/* ---------------------------------------------------------------------- */

static char board_compat[128];

int
raven_bwfm_set_board(const char *compat)
{
	size_t len;

	if (compat == NULL)
		return EINVAL;
	len = strlen(compat);
	if (len == 0 || len >= sizeof(board_compat))
		return EINVAL;
	memcpy(board_compat, compat, len + 1);
	return 0;
}

const char *
raven_bwfm_board_compatible(void)
{
	return board_compat[0] != '\0' ? board_compat : NULL;
}

int
OF_finddevice(const char *name)
{
	if (name != NULL && strcmp(name, "/") == 0 && board_compat[0] != '\0')
		return 1;
	return -1;
}

int
OF_child(int phandle)
{
	(void)phandle;
	return 0;
}

int
OF_peer(int phandle)
{
	(void)phandle;
	return 0;
}

const char *
fdtbus_get_string_index(int phandle, const char *prop, int index)
{
	if (phandle == 1 && prop != NULL && strcmp(prop, "compatible") == 0 &&
	    index == 0 && board_compat[0] != '\0')
		return board_compat;
	return NULL;
}

int
of_compatible_match(int phandle, const struct device_compatible_entry *compat)
{
	if (phandle != 1 || compat == NULL || board_compat[0] == '\0')
		return 0;
	for (; compat->compat != NULL; compat++) {
		if (strcmp(board_compat, compat->compat) == 0)
			return 1;
	}
	return 0;
}

void
fdtbus_intr_disestablish(int phandle, void *ih)
{
	(void)phandle;
	(void)ih;
}

/* ---------------------------------------------------------------------- */
/* Authenticated post-mount firmware loading (firmload(9))                 */
/* ---------------------------------------------------------------------- */

struct firmware_handle {
	const uint8_t *data;
	size_t size;
};

static struct raven_bwfm_firmware registered_fw;
static bool firmware_ready;

static bool
valid_fw_name(const char *name)
{
	if (name == NULL || name[0] == '\0' || name[0] == '/' ||
	    strstr(name, "..") != NULL || strchr(name, '/') != NULL)
		return false;
	return true;
}

int
raven_bwfm_set_firmware(const struct raven_bwfm_firmware *fw)
{
	if (fw == NULL || !valid_fw_name(fw->code_name) ||
	    fw->code == NULL || fw->code_len == 0 ||
	    !valid_fw_name(fw->nvram_name) ||
	    fw->nvram == NULL || fw->nvram_len == 0)
		return EINVAL;
	if (fw->clm != NULL && (fw->clm_len == 0 || !valid_fw_name(fw->clm_alias)))
		return EINVAL;
	registered_fw = *fw;
	firmware_ready = true;
	return 0;
}

void
raven_bwfm_clear_firmware(void)
{
	memset(&registered_fw, 0, sizeof(registered_fw));
	firmware_ready = false;
}

int
firmware_open(const char *drvname, const char *imgname, firmware_handle_t *fhp)
{
	const uint8_t *data = NULL;
	size_t size = 0;
	struct firmware_handle *fh;

	if (!firmware_ready || drvname == NULL || fhp == NULL ||
	    strcmp(drvname, "if_bwfm") != 0 || !valid_fw_name(imgname))
		return ENOENT;
	if (strcmp(imgname, registered_fw.code_name) == 0) {
		data = registered_fw.code;
		size = registered_fw.code_len;
	} else if (strcmp(imgname, registered_fw.nvram_name) == 0) {
		data = registered_fw.nvram;
		size = registered_fw.nvram_len;
	} else if (registered_fw.clm != NULL &&
	    strcmp(imgname, registered_fw.clm_alias) == 0) {
		data = registered_fw.clm;
		size = registered_fw.clm_len;
	} else {
		return ENOENT;
	}
	fh = kmem_zalloc(sizeof(*fh), KM_SLEEP);
	if (fh == NULL)
		return ENOMEM;
	fh->data = data;
	fh->size = size;
	*fhp = fh;
	return 0;
}

int
firmware_close(firmware_handle_t fh)
{
	if (fh == NULL)
		return EINVAL;
	kmem_free(fh, sizeof(*fh));
	return 0;
}

off_t
firmware_get_size(firmware_handle_t fh)
{
	return fh == NULL ? 0 : (off_t)fh->size;
}

int
firmware_read(firmware_handle_t fh, off_t offset, void *buf, size_t len)
{
	if (fh == NULL || buf == NULL || offset < 0)
		return EINVAL;
	if ((size_t)offset > fh->size || len > fh->size - (size_t)offset)
		return EIO;
	memcpy(buf, fh->data + (size_t)offset, len);
	return 0;
}

void *
firmware_malloc(size_t size)
{
	return kmem_zalloc(size, KM_SLEEP);
}

void
firmware_free(void *ptr, size_t size)
{
	kmem_free(ptr, size);
}

/* ---------------------------------------------------------------------- */
/* Regulatory gate: explicit policy, or world policy on a scan request.   */
/* ---------------------------------------------------------------------- */

struct bwfm_country_spec {
	char country_abbrev[4];
	int32_t rev;
	char ccode[4];
} __packed;

static char requested_country[3];
static int32_t requested_regrev;
static bool country_requested;
static bool rf_enabled;
static struct raven_sdmmc *active_sdmmc;
static bool logged_rf_blocked;
struct reg_country { char code[3]; uint16_t domain; };
struct reg_channel { uint16_t domain, mhz; uint8_t dbm; };
#include <raven_regdomain.h>
static uint16_t requested_domain;
static uint16_t allowed[IEEE80211_CHAN_MAX + 1];

uint16_t
raven_bwfm_channel(unsigned index)
{
	return rf_enabled && index < __arraycount(allowed) ? allowed[index] : 0;
}

/* FreeBSD brcm80211/include/brcmu_wifi.h: require both VALID bits and
 * the correct band. Radar, inactive, passive, restricted or unknown flags
 * cannot grant station operation. The initial station supports 20 MHz. */
static int
firmware_channels(struct bwfm_softc *sc, const struct bwfm_country_spec *want)
{
	struct bwfm_country_spec actual = {0};
	/* NetBSD bwfm_sdio_txctl requires the entire BCDC command, including
	 * the header and NUL-terminated iovar name, to fit one cluster. */
	uint32_t list[(MCLBYTES - sizeof(((struct bwfm_proto_bcdc_dcmd *)0)->hdr)
	    - sizeof("chanspecs")) / sizeof(uint32_t)] = {0};
	uint32_t limit = UINT32_MAX;
	memset(allowed, 0, sizeof(allowed));
	if (sc->sc_io_type != BWFM_IO_TYPE_D11AC ||
	    bwfm_fwvar_var_get_data(sc, "country", &actual, sizeof(actual)) ||
	    memcmp(&actual, want, sizeof(actual)) ||
	    bwfm_fwvar_var_get_data(sc, "chanspecs", list, sizeof(list)))
		return EIO;
	uint32_t count = le32toh(list[0]);
	if (!count || count >= __arraycount(list))
		return EINVAL;
	for (uint32_t i = 1; i <= count; i++) {
		uint32_t spec = le32toh(list[i]);
		unsigned index = spec & BWFM_CHANSPEC_CHAN_MASK;
		if (!index || index >= __arraycount(allowed))
			continue;
		struct ieee80211_channel *channel = &sc->sc_ic.ic_channels[index];
		bool five = (channel->ic_flags & IEEE80211_CHAN_5GHZ) != 0;
		if ((!five && !(channel->ic_flags & IEEE80211_CHAN_2GHZ)) ||
		    spec != (index | BWFM_CHANSPEC_D11AC_BW_20 |
		    (five ? BWFM_CHANSPEC_D11AC_BND_5G : BWFM_CHANSPEC_D11AC_BND_2G)))
			continue;
		for (size_t j = 0; j < __arraycount(reg_channels); j++) {
			const struct reg_channel *rule = &reg_channels[j];
			if (rule->domain != requested_domain || rule->mhz != channel->ic_freq)
				continue;
			uint32_t info = htole32(spec);
			if (bwfm_fwvar_var_get_data(sc, "per_chan_info", &info, sizeof(info)))
				return EIO;
			if (le32toh(info) != (3u | (five ? 4u : 0u)))
				break;
			allowed[index] = spec;
			limit = MIN(limit, 4u * rule->dbm);
			break;
		}
	}
	if (limit == UINT32_MAX)
		return EPERM;
	/* qtxpower uses quarter dBm. Never set the firmware override bit. */
	uint32_t power = UINT32_MAX;
	if (bwfm_fwvar_var_get_data(sc, "qtxpower", &power, sizeof(power)) ||
	    le32toh(power) > 0xff)
		return EIO;
	limit = MIN(limit, le32toh(power));
	power = htole32(limit);
	if (bwfm_fwvar_var_set_data(sc, "qtxpower", &power, sizeof(power)))
		return EIO;
	power = UINT32_MAX;
	if (bwfm_fwvar_var_get_data(sc, "qtxpower", &power, sizeof(power)) ||
	    le32toh(power) > limit)
		return EIO;
	return 0;
}

static int (*saved_if_init)(struct ifnet *);
static void (*saved_if_start)(struct ifnet *);
static int (*saved_newstate)(struct ieee80211com *, enum ieee80211_state, int);

static bool
is_upper_ascii(char ch)
{
	return ch >= 'A' && ch <= 'Z';
}

int
raven_bwfm_set_country(const char *iso2, int32_t regrev)
{
	rf_enabled = country_requested = false;
	requested_domain = 0;
	if (iso2 == NULL || strlen(iso2) != 2 ||
	    !is_upper_ascii(iso2[0]) || !is_upper_ascii(iso2[1]) ||
	    regrev < 0 || regrev > 999)
		return EINVAL;
	for (size_t i = 0; i < __arraycount(reg_countries); i++)
		if (!strcmp(reg_countries[i].code, iso2))
			requested_domain = reg_countries[i].domain;
	if (!requested_domain)
		return EINVAL;
	requested_country[0] = iso2[0];
	requested_country[1] = iso2[1];
	requested_country[2] = '\0';
	requested_regrev = regrev;
	country_requested = true;
	rf_enabled = false;
	return 0;
}

bool
raven_bwfm_rf_enabled(void)
{
	return rf_enabled;
}

static void
log_rf_blocked_once(void)
{
	if (!logged_rf_blocked) {
		logged_rf_blocked = true;
		rump_host_printf("bwfm: RF disabled pending regulatory verification\n");
	}
}

static int
gated_if_init(struct ifnet *ifp)
{
	if (!rf_enabled) {
		log_rf_blocked_once();
		return EPERM;
	}
	int error = saved_if_init != NULL ? saved_if_init(ifp) : EIO;
	if (error)
		rf_enabled = false;
	return error;
}

static void
gated_if_start(struct ifnet *ifp)
{
	if (!rf_enabled || !raven_bwfm_online()) {
		struct mbuf *m;

		if (!rf_enabled)
			log_rf_blocked_once();
		for (;;) {
			IF_DEQUEUE(&ifp->if_snd, m);
			if (m == NULL)
				break;
			ifp->if_oerrors++;
			m_freem(m);
		}
		return;
	}
	if (saved_if_start != NULL) {
		saved_if_start(ifp);
		/* bs_txdata queues a NetBSD SDMMC task without raising a card
		 * IRQ. Service it here, before going back to the event wait. */
		if (raven_sdmmc_work_run(active_sdmmc)) {
			rf_enabled = false;
			ifp->if_oerrors++;
		}
	}
}

static int
gated_newstate(struct ieee80211com *ic, enum ieee80211_state nstate, int arg)
{
	if (!rf_enabled && nstate != IEEE80211_S_INIT) {
		log_rf_blocked_once();
		return EPERM;
	}
	/* NetBSD's automatic scan and join both omit the channel list. */
	if (nstate == IEEE80211_S_SCAN)
		return raven_bwfm_command((const uint8_t *)"S", 1);
	if (nstate != IEEE80211_S_INIT)
		return EPERM;
	return saved_newstate != NULL ? saved_newstate(ic, nstate, arg) : EIO;
}

static int
install_reg_gate(bool world)
{
	struct ifnet *ifp = rump_host_ifnet;
	struct bwfm_softc *sc;
	struct ieee80211com *ic;

	if (ifp == NULL || ifp->if_softc == NULL)
		return ENXIO;
	sc = ifp->if_softc;
	ic = &sc->sc_ic;
	if (saved_if_init == NULL) {
		saved_if_init = ifp->if_init;
		saved_if_start = ifp->if_start;
		saved_newstate = ic->ic_newstate;
		ifp->if_init = gated_if_init;
		ifp->if_start = gated_if_start;
		ic->ic_newstate = gated_newstate;
	}
	rf_enabled = false;
	if (!world && !country_requested) {
		log_rf_blocked_once();
		return 0;
	}
	struct bwfm_country_spec spec = {
		.country_abbrev = { requested_country[0], requested_country[1], 0, 0 },
		.rev = (int32_t)htole32((uint32_t)requested_regrev),
		.ccode = { requested_country[0], requested_country[1], 0, 0 },
	};
	/* bwfm_process_blob returns void, even on a failed CLM download. */
	uint32_t status = UINT32_MAX;
	if (bwfm_fwvar_var_get_data(sc, "clmload_status", &status, sizeof(status)) || status)
		return EIO;
	int error;
	if (world) {
		/* Preserve the controller's factory policy, including non-ISO
		 * firmware domain identifiers. Never send a synthetic country. */
		requested_domain = 0;
		memset(&spec, 0, sizeof(spec));
		error = bwfm_fwvar_var_get_data(sc, "country", &spec, sizeof(spec));
		if (!error && (!spec.ccode[0] || !spec.ccode[1] ||
		    !memchr(spec.ccode, 0, sizeof(spec.ccode))))
			error = EIO;
	} else {
		error = bwfm_fwvar_var_set_data(sc, "country", &spec, sizeof(spec));
	}
	if (error == 0)
		error = firmware_channels(sc, &spec);
	if (error != 0) {
		rump_host_printf("bwfm: regulatory verification failed error=%d; RF disabled\n", error);
		return error;
	}
	ic->ic_roaming = IEEE80211_ROAMING_MANUAL;
	rf_enabled = true;
	rump_host_printf("bwfm: %s station policy verified\n", world ? "world" : "configured");
	return 0;
}

int
raven_bwfm_install_reg_gate(void)
{
	return install_reg_gate(false);
}

/* ---------------------------------------------------------------------- */
/* Single-threaded CV wait pumping deferred SDIO work and real IRQ         */
/* ---------------------------------------------------------------------- */

static int active_irq_handle = -1;
static bool cv_in_wait;
static uint64_t cv_wake_gen;
static kcondvar_t *cv_waiting_on;

/* EVQ_WAIT only observes a level. IRQ_WAIT consumes the pending delivery;
 * otherwise the shared MMC line cannot restore SDIO on the donor's ACK. */
static int
sdio_wait_irq(struct raven_sdmmc *host, long timeout_ns)
{
	long delivered = raven_syscall2(RAVEN_SYSCALL_IRQ_WAIT,
	    active_irq_handle, timeout_ns);
	if (delivered <= 0)
		return (int)-delivered;
	return raven_sdmmc_irq(host);
}

static uint64_t
host_now_ms(void *ctx)
{
	struct timespec ts;

	(void)ctx;
	if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0)
		return 0;
	return (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)(ts.tv_nsec / 1000000L);
}

void
raven_bwfm_cv_wake(kcondvar_t *cv)
{
	if (cv_waiting_on == cv)
		cv_wake_gen++;
}

int
raven_bwfm_cv_timedwait(kcondvar_t *cv, kmutex_t *mtx, int timeout_ticks)
{
	uint64_t start_gen, deadline;
	int rc = EWOULDBLOCK;

	if (active_sdmmc == NULL || cv_in_wait || timeout_ticks <= 0) {
		int sec = timeout_ticks > 0 ? timeout_ticks / 1000 : 0;
		long ns = timeout_ticks > 0 ? (long)(timeout_ticks % 1000) * 1000000L : 0;
		struct timespec delay = { sec, ns };

		mutex_exit(mtx);
		(void)nanosleep(&delay, NULL);
		mutex_enter(mtx);
		return EWOULDBLOCK;
	}
	cv_in_wait = true;
	cv_waiting_on = cv;
	start_gen = cv_wake_gen;
	deadline = host_now_ms(NULL) + (uint64_t)timeout_ticks;
	mutex_exit(mtx);
	for (;;) {
		int error = raven_sdmmc_work_run(active_sdmmc);
		if (error != 0) {
			rump_host_printf("bwfm: SDMMC work failed error=%d\n", error);
			break;
		}
		if (cv_wake_gen != start_gen) {
			rc = 0;
			break;
		}
		uint64_t now = host_now_ms(NULL);
		if (now >= deadline)
			break;
		/* During attach this is the only wait source. Run the queued
		 * donor task at the top of the loop with the CV mutex dropped. */
		error = sdio_wait_irq(active_sdmmc, (long)((deadline - now) * 1000000ULL));
		if (error != 0 && error != EINTR) {
			rump_host_printf("bwfm: SDIO IRQ wait failed error=%d\n", error);
			break;
		}
	}
	cv_waiting_on = NULL;
	cv_in_wait = false;
	mutex_enter(mtx);
	return rc;
}

/* ---------------------------------------------------------------------- */
/* SDHCI MMIO, platform clock, strict UFS firmware read and WLAN service   */
/* ---------------------------------------------------------------------- */

static int
sdio_read_reg(void *ctx, size_t offset, uint32_t *out)
{
	volatile uint8_t *base = ctx;

	if (offset > 252 || (offset & 3) != 0)
		return EINVAL;
	*out = *(volatile uint32_t *)(base + offset);
	return 0;
}

static int
sdio_write_reg(void *ctx, size_t offset, uint32_t value, uint8_t width)
{
	volatile uint8_t *base = ctx;

	(void)width;
	if (offset > 252 || (offset & 3) != 0)
		return EINVAL;
	*(volatile uint32_t *)(base + offset) = value;
	return 0;
}

static int
sdio_delay_us(void *ctx, uint32_t us)
{
	struct timespec ts = { (time_t)(us / 1000000U), (long)(us % 1000000U) * 1000L };

	(void)ctx;
	while (nanosleep(&ts, &ts) < 0) {
		if (errno != EINTR)
			return ETIMEDOUT;
	}
	return 0;
}

static int
sdio_exec_cb(void *cookie, uint16_t opcode, uint32_t arg, uint16_t block_size,
    uint8_t *data, size_t len, uint32_t *resp)
{
	(void)cookie;
	return raven_sdio_owner_exec(opcode, arg, block_size, data, len, resp);
}

static int
sdio_enable_irq_cb(void *cookie, int enable)
{
	(void)cookie;
	return raven_sdio_owner_set_irq(enable);
}

static int
sdio_ack_irq_cb(void *cookie)
{
	(void)cookie;
	if (active_irq_handle < 0)
		return 0;
	long rc = raven_syscall1(RAVEN_SYSCALL_IRQ_ACK, active_irq_handle);
	return rc < 0 ? (int)-rc : 0;
}

static int
sdio_irq_pump(void *cookie)
{
	struct raven_sdmmc *host = cookie;
	/* As in rump_host_intr_wait after EVQ readiness, zero would block
	 * indefinitely if another control wait already consumed the IRQ. */
	int err = sdio_wait_irq(host, 1);

	if (err == 0)
		err = raven_sdmmc_work_run(host);
	return err;
}

static int
read_sdio_clock(uint32_t *hz_out)
{
	uint8_t bytes[4];
	int last = ENOENT;

	for (unsigned attempt = 0; attempt < 100; attempt++) {
		long handle = raven_syscall6(RAVEN_SYSCALL_OPEN,
		    (long)"plat:radio/sdio", 15, 1, 0, 0, 0);
		if (handle >= 0) {
			long n = raven_syscall6(RAVEN_SYSCALL_READ, handle,
			    (long)bytes, sizeof(bytes), 0, 0, 0);
			(void)raven_syscall1(RAVEN_SYSCALL_CLOSE, handle);
			if (n != 4)
				return EPROTO;
			*hz_out = le32dec(bytes);
			return *hz_out == 0 ? EPROTO : 0;
		}
		last = (int)-handle;
		if (last != ENOENT && last != ENXIO && last != EAGAIN && last != EINTR)
			return last;
		(void)sdio_delay_us(NULL, 5000);
	}
	return ETIMEDOUT;
}

static int
read_strict_file(const char *path, size_t max_bytes, bool allow_group_write_ro,
    uint8_t **out_buf, size_t *out_len)
{
	int fd = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK);
	struct stat st;
	uint8_t *buf;
	size_t off = 0;

	if (fd < 0)
		return errno;
	if (fstat(fd, &st) != 0) {
		int e = errno;
		close(fd);
		return e;
	}
	bool mode_ok = allow_group_write_ro ?
	    ((st.st_mode & 07777) == 0444 || (st.st_mode & 07777) == 0644) :
	    ((st.st_mode & 07777) == 0444);
	if (!S_ISREG(st.st_mode) || st.st_uid != 0 || st.st_gid != 0 ||
	    st.st_nlink != 1 || !mode_ok || st.st_size <= 0 ||
	    (size_t)st.st_size > max_bytes) {
		close(fd);
		return EACCES;
	}
	buf = kmem_alloc((size_t)st.st_size, KM_SLEEP);
	if (buf == NULL) {
		close(fd);
		return ENOMEM;
	}
	while (off < (size_t)st.st_size) {
		ssize_t n = read(fd, buf + off, (size_t)st.st_size - off);
		if (n <= 0) {
			kmem_free(buf, (size_t)st.st_size);
			close(fd);
			return EIO;
		}
		off += (size_t)n;
	}
	uint8_t extra;
	if (read(fd, &extra, 1) != 0) {
		kmem_free(buf, (size_t)st.st_size);
		close(fd);
		return EIO;
	}
	close(fd);
	*out_buf = buf;
	*out_len = off;
	return 0;
}

static int
firmware_names(const struct raven_wifi_names *names, char *code,
    char *nvram, char *clm, char *alias)
{
	if (names->code_len >= 96 || names->nvram_len >= 96 || names->clm_len >= 96)
		return ENAMETOOLONG;
	memcpy(code, names->code, names->code_len);
	code[names->code_len] = '\0';
	memcpy(nvram, names->nvram, names->nvram_len);
	nvram[names->nvram_len] = '\0';
	memcpy(clm, names->clm, names->clm_len);
	clm[names->clm_len] = '\0';
	if (!valid_fw_name(code) || !valid_fw_name(nvram) || !valid_fw_name(clm))
		return EINVAL;
	/* NetBSD requests the code basename with the CLM suffix. The package
	 * may use a different vendor prefix on disk. */
	const char *suffix = strrchr(code, '.');
	if (suffix == NULL || suffix == code || strcmp(suffix, ".bin") != 0)
		return EINVAL;
	size_t stem = (size_t)(suffix - code);
	if (stem + sizeof(".clm_blob") > 96)
		return ENAMETOOLONG;
	memcpy(alias, code, stem);
	memcpy(alias + stem, ".clm_blob", sizeof(".clm_blob"));
	return 0;
}

static int
firmware_path(const struct raven_wifi_names *names, const char *file,
    char *path, size_t capacity)
{
	if (names->directory_len >= capacity)
		return ENAMETOOLONG;
	memcpy(path, names->directory, names->directory_len);
	size_t remaining = capacity - names->directory_len;
	char *tail = path + names->directory_len;
	int n = file == NULL ? snprintf(tail, remaining, "/SHA256SUMS") :
	    snprintf(tail, remaining, "/wifi/%s", file);
	return n < 0 || (size_t)n >= remaining ? ENAMETOOLONG : 0;
}

static int
wait_and_load_firmware(uint32_t chip, uint8_t rev, const char *board,
    uint8_t **code_out, size_t *code_len,
    uint8_t **nvram_out, size_t *nvram_len,
    uint8_t **clm_out, size_t *clm_len,
    char *code_name, char *nvram_name, char *clm_alias)
{
	struct raven_wifi_names names;
	char clm_file[96], path[160];
	int err = raven_sdio_owner_wifi_names(chip, rev, board, &names);
	if (!err)
		err = firmware_names(&names, code_name, nvram_name, clm_file, clm_alias);
	if (!err)
		err = firmware_path(&names, NULL, path, sizeof(path));
	if (err != 0)
		return err;

	uint8_t *sums = NULL;
	size_t sums_len = 0;
	for (unsigned attempt = 0; attempt < 300; attempt++) {
		err = read_strict_file(path, 16384, false, &sums, &sums_len);
		if (err == 0)
			break;
		if (err != ENOENT && err != ENXIO && err != EAGAIN)
			break;
		(void)sdio_delay_us(NULL, 100000);
	}
	if (err != 0) {
		rump_host_printf("bwfm: inventory read %s error=%d\n", path, err);
		return err;
	}

	uint8_t *code = NULL, *nvram = NULL, *clm = NULL;
	size_t cl = 0, nl = 0, ml = 0;
	err = firmware_path(&names, code_name, path, sizeof(path));
	if (!err)
		err = read_strict_file(path, 1024 * 1024, false, &code, &cl);
	if (!err)
		err = firmware_path(&names, nvram_name, path, sizeof(path));
	if (!err)
		err = read_strict_file(path, 65536, false, &nvram, &nl);
	if (!err)
		err = firmware_path(&names, clm_file, path, sizeof(path));
	if (!err)
		err = read_strict_file(path, 262144, false, &clm, &ml);
	if (err == 0) {
		err = raven_sdio_owner_verify_firmware(chip, rev, board,
		    sums, sums_len, code, cl, nvram, nl, clm, ml);
	} else {
		rump_host_printf("bwfm: payload read %s error=%d\n", path, err);
	}
	kmem_free(sums, sums_len);
	if (err != 0) {
		if (code != NULL) kmem_free(code, cl);
		if (nvram != NULL) kmem_free(nvram, nl);
		if (clm != NULL) kmem_free(clm, ml);
		return err;
	}
	*code_out = code; *code_len = cl;
	*nvram_out = nvram; *nvram_len = nl;
	*clm_out = clm; *clm_len = ml;
	return 0;
}

static int
parse_country(const uint8_t *buf, size_t len)
{
	if (len && buf[len - 1] == '\n') {
		len--;
		if (len && buf[len - 1] == '\r')
			len--;
	}
	if (len != 2 && (len < 4 || len > 6 || buf[2] != ' '))
		return EINVAL;
	char iso[3] = {buf[0], buf[1], 0};
	int32_t rev = 0;
	for (size_t i = 3; i < len; i++) {
		if (buf[i] < '0' || buf[i] > '9')
			return EINVAL;
		rev = rev * 10 + buf[i] - '0';
	}
	return raven_bwfm_set_country(iso, rev);
}

static int
activate_country(const uint8_t *buf, size_t len)
{
	struct ifnet *ifp = rump_host_ifnet;
	if (ifp == NULL || !ifp->if_init)
		return ENXIO;
	if (rf_enabled || (ifp->if_flags & IFF_RUNNING))
		return EBUSY;
	bool world = buf == NULL;
	if (world && (len || country_requested))
		return EPERM;
	int error = world ? 0 : parse_country(buf, len);
	if (!error)
		error = install_reg_gate(world);
	if (error)
		return error;
	IFNET_LOCK(ifp);
	ifp->if_flags |= IFF_UP;
	error = ifp->if_init(ifp);
	IFNET_UNLOCK(ifp);
	return error;
}

static int
load_country_file(bool activate)
{
	uint8_t *buf = NULL;
	size_t len = 0;
	int error = read_strict_file("/etc/raven/wifi-country", 32, true, &buf, &len);
	if (error == ENOENT && activate)
		return activate_country(NULL, 0);
	if (error)
		return error;
	error = activate ? activate_country(buf, len) : parse_country(buf, len);
	kmem_free(buf, len);
	return error;
}

int
raven_bwfm_activate(void)
{
	return load_country_file(true);
}

static const char *
bwfm_argument(int argc, char **argv, const char *key)
{
	size_t n = strlen(key);

	for (int i = 1; i < argc; i++) {
		if (strncmp(argv[i], key, n) == 0)
			return argv[i] + n;
	}
	return NULL;
}

int
rump_bwfm_main(int argc, char **argv)
{
	const char *compat = bwfm_argument(argc, argv, "compat=");
	const char *country = bwfm_argument(argc, argv, "wifi_country=");
	const char *regrev_s = bwfm_argument(argc, argv, "wifi_regrev=");
	int32_t regrev = 0;
	uint32_t base_hz = 0;
	struct raven_sdio_owner_info info;
	struct raven_sdmmc *sdmmc = NULL;
	struct device sdmmc_dev;
	struct sdmmc_attach_args saa;
	uint8_t *code = NULL, *nvram = NULL, *clm = NULL;
	size_t code_len = 0, nvram_len = 0, clm_len = 0;
	char code_name[96], nvram_name[96], clm_alias[96];

	if (rump_host_runtime_init() != 0)
		return EIO;
	if (compat == NULL || raven_bwfm_set_board(compat) != 0) {
		rump_host_printf("bwfm: missing live board compatible\n");
		return EINVAL;
	}
	if (country != NULL) {
		if (regrev_s != NULL) {
			char *end = NULL;
			long v = strtol(regrev_s, &end, 10);
			if (end == regrev_s || *end != '\0' || v < 0 || v > 999)
				return EINVAL;
			regrev = (int32_t)v;
		}
		if (raven_bwfm_set_country(country, regrev) != 0)
			return EINVAL;
	}
	int err = read_sdio_clock(&base_hz);
	if (err != 0) {
		rump_host_printf("bwfm: plat:radio/sdio unavailable error=%d\n", err);
		return err;
	}
	void *mmio = rump_host_map(3, 4096, 1);
	if (mmio == NULL) {
		rump_host_printf("bwfm: SDIO MMIO map failed\n");
		return ENXIO;
	}
	active_irq_handle = 4;

	err = raven_sdio_owner_open(mmio, sdio_read_reg, sdio_write_reg,
	    host_now_ms, sdio_delay_us, base_hz, &info);
	if (err != 0) {
		rump_host_printf("bwfm: SDIO init/identify failed error=%d\n", err);
		return err;
	}
	rump_host_printf("bwfm: SDIO %u Hz product=0x%04x chip=0x%04x rev=%u funcs=%zu\n",
	    info.rate_hz, info.product, info.chip, info.rev, info.count);

	err = wait_and_load_firmware(info.chip, info.rev, compat,
	    &code, &code_len, &nvram, &nvram_len, &clm, &clm_len,
	    code_name, nvram_name, clm_alias);
	if (err != 0) {
		rump_host_printf("bwfm: firmware load failed error=%d\n", err);
		raven_sdio_owner_close();
		return err;
	}
	if (!country_requested)
		(void)load_country_file(false);

	struct raven_bwfm_firmware fw = {
		.code_name = code_name, .code = code, .code_len = code_len,
		.nvram_name = nvram_name, .nvram = nvram, .nvram_len = nvram_len,
		.clm_alias = clm_alias, .clm = clm, .clm_len = clm_len,
	};
	err = raven_bwfm_set_firmware(&fw);
	if (err != 0) {
		rump_host_printf("bwfm: firmware registration failed error=%d\n", err);
		raven_sdio_owner_close();
		return err;
	}

	size_t cluster_bytes = 512 * 1024;
	void *clusters = kmem_zalloc(cluster_bytes, KM_SLEEP);
	if (clusters == NULL) {
		raven_sdio_owner_close();
		return ENOMEM;
	}
	rump_host_dma_configure(-1, clusters, cluster_bytes, 0);
	(void)rump_dma_reserve_tx(RUMP_NIC_TX_BUFFERS);

	raven_bwfm_init_80211_funcs();
	sdmmc = raven_sdmmc_new();
	if (sdmmc == NULL) {
		raven_sdio_owner_close();
		return ENOMEM;
	}
	memset(&sdmmc_dev, 0, sizeof(sdmmc_dev));
	sdmmc_dev.dv_cfdriver = &sdmmc_cd;
	sdmmc_dev.dv_class = DV_BUS;
	snprintf(sdmmc_dev.dv_xname, sizeof(sdmmc_dev.dv_xname), "sdmmc0");
	sdmmc_dev.dv_private = &sdmmc->slot;

	err = raven_sdmmc_bind(sdmmc, info.functions, info.count, info.rca,
	    info.max_block_size, sdio_exec_cb, NULL,
	    sdio_enable_irq_cb, sdio_ack_irq_cb, NULL, &sdmmc_dev);
	if (err != 0) {
		rump_host_printf("bwfm: raven_sdmmc_bind failed error=%d\n", err);
		raven_sdmmc_free(sdmmc);
		raven_sdio_owner_close();
		return err;
	}
	active_sdmmc = sdmmc;
	err = raven_sdmmc_attach_args(sdmmc, 1, &saa);
	if (err != 0) {
		rump_host_printf("bwfm: attach args failed error=%d\n", err);
		raven_sdmmc_free(sdmmc);
		raven_sdio_owner_close();
		return err;
	}
	config_init(rump_cfdata);
	device_t attached = config_found(&sdmmc_dev, &saa, NULL, NULL);
	if (attached == NULL) {
		rump_host_printf("bwfm: bwfm_sdio did not attach\n");
		raven_sdmmc_free(sdmmc);
		raven_sdio_owner_close();
		return ENXIO;
	}
	/* Unmask the isolated SDIO IRQ handle before mountroot runs bwfm_attach's
	 * first control command (which waits on sc_rxctl_cv). */
	err = sdio_ack_irq_cb(NULL);
	if (err == 0)
		raven_bwfm_run_mountroot();
	raven_bwfm_clear_firmware();
	kmem_free(code, code_len);
	kmem_free(nvram, nvram_len);
	kmem_free(clm, clm_len);

	if (err != 0) {
		rump_host_printf("bwfm: SDIO IRQ arm failed error=%d\n", err);
		raven_sdmmc_free(sdmmc);
		raven_sdio_owner_close();
		return err;
	}
	if (rump_host_ifnet == NULL) {
		rump_host_printf("bwfm: attach hook completed without registering wlan interface\n");
		raven_sdmmc_free(sdmmc);
		raven_sdio_owner_close();
		return ENXIO;
	}
	(void)raven_bwfm_install_reg_gate();

	size_t ring_bytes = roundup(RUMP_NIC_RING_LEN, 4096);
	long mem_handle = raven_syscall2(RAVEN_SYSCALL_MEMOBJ_CREATE, (long)ring_bytes, 0);
	if (mem_handle < 0)
		return (int)-mem_handle;
	/* Map with SHARED=2 (MAP_SHARED) so netd and bwfm see one shared ring. */
	long ring_va = raven_syscall6(RAVEN_SYSCALL_MAP, 0, mem_handle, 0, 0,
	    (long)ring_bytes, 3 | (2 << 8));
	if (ring_va < 0)
		return (int)-ring_va;
	rump_nic_set_irq_hook(sdio_irq_pump, sdmmc);
	return rump_nic_serve_mem((int)mem_handle, (void *)(uintptr_t)ring_va,
	    ring_bytes, active_irq_handle, "wlan",
	    bwfm_argument(argc, argv, "test=1") != NULL);
}
