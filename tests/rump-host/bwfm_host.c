/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Host unit test for bwfm_services.c and bwfm_glue.c: pool_cache, firmload,
 * live FDT board compatible, explicit regulatory country gate, and real
 * proprietary/firmware/cypress verification through raven-sdio-owner.
 */
#include <assert.h>
#include <errno.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>

#include <raven_bwfm.h>
#include <raven_host_syscall.h>
#include <raven_sdmmc.h>
#include <sys/pool.h>
#include <sys/mbuf.h>
#include <net/if.h>
#include <net/if_ether.h>
#include <net/if_media.h>
#include <net80211/ieee80211_var.h>
#include <dev/firmload.h>
#include <dev/fdt/fdtvar.h>
#include <dev/ofw/openfirm.h>
#include <dev/ic/bwfmreg.h>
#include <dev/ic/bwfmvar.h>
#include <prop/proplib.h>

#undef malloc
#undef free
#undef realloc

/* Minimal host runtime backing for the unit test (production uses librumpuser). */
struct ifnet *rump_host_ifnet;
bool rump_host_trace;
static int init_calls, start_calls, newstate_calls, fwvar_calls, fwvar_result;
static char last_fwvar[32];
static uint8_t last_country_payload[16];
static size_t last_country_len;
static uint32_t chan_info, power;
static bool wrong_country;
static bool clm_failed;
static bool online;
static int init_error;
static unsigned tx_work, scans, country_writes, country_reads;
static bool changed_default;
extern int bwfm_test_activate(const uint8_t *, size_t, struct raven_sdmmc *);
extern void bwfm_test_start(struct raven_sdmmc *);
bool raven_bwfm_online(void) { return online; }
int raven_bwfm_command(const uint8_t *cmd, size_t n)
{
	assert(n == 1 && *cmd == 'S');
	scans++;
	return 0;
}
static uint8_t applied[12];

int
bwfm_fwvar_var_get_data(struct bwfm_softc *sc, const char *name, void *data, size_t len)
{
	(void)sc;
	if (!strcmp(name, "clmload_status")) {
		assert(len == sizeof(uint32_t));
		*(uint32_t *)data = clm_failed;
	} else if (!strcmp(name, "country")) {
		assert(len == sizeof(applied));
		memcpy(data, applied, len);
		country_reads++;
		if (wrong_country || (changed_default && country_reads > 1))
			((char *)data)[0] ^= 1;
	} else if (!strcmp(name, "chanspecs")) {
		assert(sizeof(((struct bwfm_proto_bcdc_dcmd *)0)->hdr) +
		    strlen(name) + 1 + len <= MCLBYTES);
		uint32_t *list = data;
		list[0] = 2;
		list[1] = BWFM_CHANSPEC_D11AC_BW_20 | 1;
		list[2] = BWFM_CHANSPEC_D11AC_BW_40 | 3;
	} else if (!strcmp(name, "per_chan_info")) {
		assert(*(uint32_t *)data == (BWFM_CHANSPEC_D11AC_BW_20 | 1));
		*(uint32_t *)data = chan_info;
	} else if (!strcmp(name, "qtxpower")) {
		*(uint32_t *)data = power;
	} else
		return EINVAL;
	return 0;
}
static int ctor_calls, dtor_calls;

void *kmem_alloc(size_t n, int f) { (void)f; return malloc(n); }
void *kmem_zalloc(size_t n, int f) { (void)f; return calloc(1, n); }
void kmem_free(void *p, size_t n) { (void)n; free(p); }
void mutex_init(kmutex_t *m, int t, int i) { (void)t; (void)i; m->mtx_obj = malloc(1); }
void mutex_destroy(kmutex_t *m) { free(m->mtx_obj); m->mtx_obj = NULL; }
void mutex_enter(kmutex_t *m) { (void)m; }
void mutex_exit(kmutex_t *m) { (void)m; }
bool mutex_owned(kmutex_t *m) { return m->mtx_obj != NULL; }
void rump_host_printf(const char *fmt, ...) { (void)fmt; }
void rump_host_vprintf(const char *fmt, va_list ap) { (void)fmt; (void)ap; }
int rump_host_runtime_init(void) { return 0; }
void *rump_host_map(int h, bus_size_t n, int w) { (void)h; (void)n; (void)w; return NULL; }
void rump_host_dma_configure(int h, void *va, bus_size_t s, uint64_t b) { (void)h; (void)va; (void)s; (void)b; }
int rump_dma_reserve_tx(unsigned int n) { (void)n; return 0; }
int rump_nic_serve_mem(int h, void *m, size_t n, int i, const char *s, bool t) { (void)h; (void)m; (void)n; (void)i; (void)s; (void)t; return 0; }
void rump_nic_set_irq_hook(int (*f)(void *), void *c) { (void)f; (void)c; }
void rump_nic_input(const void *f, size_t n) { (void)f; (void)n; }
int rumpuser_getrandom(void *b, size_t n, int f, size_t *d) { (void)f; memset(b, 0x5a, n); *d = n; return 0; }
void getmicrouptime(struct timeval *tv) { tv->tv_sec = 1; tv->tv_usec = 0; }
void *rump_dma_cluster_alloc(void) { return malloc(MCLBYTES); }
void *rump_dma_tx_cluster_alloc(void) { return malloc(MCLBYTES); }
void rump_dma_cluster_free(void *p) { free(p); }
void if_attach(struct ifnet *ifp) { (void)ifp; }
int ether_ioctl(struct ifnet *ifp, u_long cmd, void *d) { (void)ifp; (void)cmd; (void)d; return 0; }
void rust_eh_personality(void) { abort(); }
static void test_80211_setup(void) {}
static void const *const __dummy_link_set __attribute__((section("link_set_ieee80211_funcs"), used)) = (const void *)&test_80211_setup;
void panic(const char *fmt, ...) { (void)fmt; abort(); }
void config_init(struct cfdata *t) { (void)t; }
device_t config_found(device_t p, void *a, cfprint_t pr, const struct cfargs *cf) { (void)p; (void)a; (void)pr; (void)cf; return NULL; }
int raven_sdmmc_bind(struct raven_sdmmc *h, const struct raven_sdio_function *f, size_t c, uint16_t r, uint16_t m, raven_sdio_exec e, void *ck, raven_sdio_intr_enable ie, raven_sdio_intr_ack ia, void *ic, device_t d) {
	(void)h; (void)f; (void)c; (void)r; (void)m; (void)e; (void)ck; (void)ie; (void)ia; (void)ic; (void)d;
	return EINVAL;
}
struct raven_sdmmc *raven_sdmmc_new(void) { return NULL; }
void raven_sdmmc_free(struct raven_sdmmc *h) { (void)h; }
int raven_sdmmc_attach_args(struct raven_sdmmc *h, unsigned int n, struct sdmmc_attach_args *a) { (void)h; (void)n; (void)a; return EINVAL; }
extern int bwfm_test_irq(struct raven_sdmmc *, int);
extern int bwfm_test_control(struct raven_sdmmc *, int, kcondvar_t *, kmutex_t *);
extern void raven_bwfm_cv_wake(kcondvar_t *);
static const int test_irq = 17;
static long pending;
static unsigned dispatched, completed;
static kcondvar_t *reply;

long
raven_syscall6(long nr, long a, long b, long c, long d, long e, long f)
{
	(void)c; (void)d; (void)e; (void)f;
	assert(nr == RAVEN_SYSCALL_IRQ_WAIT && a == test_irq && b > 0);
	long count = pending;
	pending = 0;
	return count;
}
long raven_syscall1(long nr, long a) { return raven_syscall6(nr, a, 0, 0, 0, 0, 0); }
long raven_syscall2(long nr, long a, long b) { return raven_syscall6(nr, a, b, 0, 0, 0, 0); }

int
raven_sdmmc_irq(struct raven_sdmmc *h)
{
	assert(h != NULL && pending == 0);
	dispatched++;
	return 0;
}

int
raven_sdmmc_work_run(struct raven_sdmmc *h)
{
	assert(h != NULL);
	tx_work++;
	if (completed != dispatched) {
		completed++;
		if (reply != NULL)
			raven_bwfm_cv_wake(reply);
	}
	return 0;
}
struct cfdata rump_cfdata[1];
struct cfdriver sdmmc_cd;

int
bwfm_fwvar_var_set_data(struct bwfm_softc *sc, const char *name, void *data, size_t len)
{
	(void)sc;
	fwvar_calls++;
	snprintf(last_fwvar, sizeof(last_fwvar), "%s", name);
	last_country_len = len <= sizeof(last_country_payload) ? len : sizeof(last_country_payload);
	memcpy(last_country_payload, data, last_country_len);
	if (!strcmp(name, "country")) {
		country_writes++;
		memcpy(applied, data, sizeof(applied));
	}
	if (!strcmp(name, "qtxpower"))
		memcpy(&power, data, sizeof(power));
	return fwvar_result;
}

static int test_ctor(void *arg, void *obj, int flags) { (void)arg; (void)obj; (void)flags; ctor_calls++; return 0; }
static void test_dtor(void *arg, void *obj) { (void)arg; (void)obj; dtor_calls++; }
static int fake_init(struct ifnet *ifp) { (void)ifp; init_calls++; return init_error; }
static void fake_start(struct ifnet *ifp) { (void)ifp; start_calls++; }
static int fake_newstate(struct ieee80211com *ic, enum ieee80211_state s, int a) { (void)ic; (void)s; (void)a; newstate_calls++; return 0; }

extern int raven_bwfm_cv_timedwait(kcondvar_t *, kmutex_t *, int);
extern int bwfm_test_paths(uint32_t, uint8_t, const char *, char *, char *, char *);
extern int raven_sdio_owner_verify_firmware(uint32_t chip, uint8_t rev,
    const char *board, const uint8_t *sums, size_t sums_len,
    const uint8_t *code, size_t code_len, const uint8_t *nvram, size_t nvram_len,
    const uint8_t *clm, size_t clm_len);

static uint8_t *
slurp(const char *path, size_t *len_out)
{
	FILE *f = fopen(path, "rb");
	assert(f != NULL);
	fseek(f, 0, SEEK_END);
	long n = ftell(f);
	assert(n > 0);
	fseek(f, 0, SEEK_SET);
	uint8_t *buf = malloc((size_t)n);
	assert(buf != NULL);
	assert(fread(buf, 1, (size_t)n, f) == (size_t)n);
	fclose(f);
	*len_out = (size_t)n;
	return buf;
}

int
main(void)
{
	/* 1. pool_cache primes, zeroes on PR_ZERO, reuses and destroys cleanly. */
	pool_cache_t pc = pool_cache_init(32, 0, 0, 0, "test", NULL, 0, test_ctor, test_dtor, NULL);
	assert(pc != NULL);
	assert(pool_cache_prime(pc, 4) == 4);
	assert(ctor_calls == 4);
	uint8_t *obj = pool_cache_get(pc, PR_NOWAIT);
	assert(obj != NULL);
	memset(obj, 0xaa, 32);
	pool_cache_put(pc, obj);
	uint8_t *obj2 = pool_cache_get(pc, PR_NOWAIT | PR_ZERO);
	assert(obj2 == obj);
	for (size_t i = 0; i < 32; i++)
		assert(obj2[i] == 0);
	pool_cache_put(pc, obj2);
	pool_cache_destroy(pc);
	assert(dtor_calls == 4);

	/* 2. Live board compatible (no default) and __BITS(lo, hi) ordering. */
	assert(OF_finddevice("/") == -1);
	assert(raven_bwfm_set_board("") == EINVAL);
	assert(raven_bwfm_set_board("raspberrypi,4-model-b") == 0);
	assert(OF_finddevice("/") == 1);
	assert(strcmp(fdtbus_get_string_index(1, "compatible", 0), "raspberrypi,4-model-b") == 0);
	const char *prop_str = "stale";
	assert(!prop_dictionary_get_string(NULL, "device-path", &prop_str) && prop_str == NULL);
	assert(__BITS(0, 8) == 0x1ffUL);
	assert(__BITS(8, 0) == 0x1ffUL);
	assert(__BITS(11, 13) == 0x3800UL);
	assert(__BITS(11, 12) == 0x1800UL);
	assert(__BITS(0, 3) == 0xfUL);
	assert(__BITS(7, 3) == 0xf8UL);
	assert(__BITS(0, 31) == 0xffffffffUL);
	assert(((BWFM_FWSEL_REV_LE(8) + BWFM_FWSEL_REV_GE(10)) & __BIT(6)) != 0);
	assert(((BWFM_FWSEL_REV_LE(8) + BWFM_FWSEL_REV_GE(10)) & __BIT(9)) == 0);

	/* 3. firmload rejects bad driver, traversal and unknown images. */
	const uint8_t code_stub[] = { 1, 2, 3, 4 };
	const uint8_t nv_stub[] = { 'a', '=', '1', '\n' };
	const uint8_t clm_stub[] = { 9, 8, 7 };
	struct raven_bwfm_firmware fw = {
		.code_name = "brcmfmac43455-sdio.bin", .code = code_stub, .code_len = sizeof(code_stub),
		.nvram_name = "brcmfmac43455-sdio.raspberrypi,4-model-b.txt", .nvram = nv_stub, .nvram_len = sizeof(nv_stub),
		.clm_alias = "brcmfmac43455-sdio.clm_blob", .clm = clm_stub, .clm_len = sizeof(clm_stub),
	};
	assert(raven_bwfm_set_firmware(&fw) == 0);
	firmware_handle_t fh = NULL;
	assert(firmware_open("other", fw.code_name, &fh) == ENOENT);
	assert(firmware_open("if_bwfm", "../secret", &fh) == ENOENT);
	assert(firmware_open("if_bwfm", "sub/file.bin", &fh) == ENOENT);
	assert(firmware_open("if_bwfm", "unknown.bin", &fh) == ENOENT);
	assert(firmware_open("if_bwfm", fw.clm_alias, &fh) == 0);
	assert(firmware_get_size(fh) == (off_t)sizeof(clm_stub));
	uint8_t out[4] = { 0 };
	assert(firmware_read(fh, 1, out, 3) == EIO);
	assert(firmware_read(fh, 0, out, 3) == 0);
	assert(memcmp(out, clm_stub, 3) == 0);
	assert(firmware_close(fh) == 0);
	raven_bwfm_clear_firmware();
	assert(firmware_open("if_bwfm", fw.code_name, &fh) == ENOENT);

	/* 4. Real proprietary/firmware/cypress authentication + tamper rejection. */
	char inventory[160], blob_path[160], alias[96];
	assert(bwfm_test_paths(0x4345, 6, "raspberrypi,4-model-b",
	    inventory, blob_path, alias) == 0);
	assert(strcmp(inventory, "/lib/firmware/cypress/SHA256SUMS") == 0);
	assert(strcmp(blob_path, "/lib/firmware/cypress/wifi/cyfmac43455-sdio.clm_blob") == 0);
	assert(strcmp(alias, "brcmfmac43455-sdio.clm_blob") == 0);
	assert(bwfm_test_paths(0x4345, 9, "raspberrypi,4-model-b",
	    inventory, blob_path, alias) != 0);
	size_t sl = 0, cl = 0, nl = 0, ml = 0;
	uint8_t *sums = slurp("proprietary/firmware/cypress/SHA256SUMS", &sl);
	uint8_t *code = slurp("proprietary/firmware/cypress/wifi/brcmfmac43455-sdio.bin", &cl);
	uint8_t *nv = slurp("proprietary/firmware/cypress/wifi/brcmfmac43455-sdio.raspberrypi,4-model-b.txt", &nl);
	uint8_t *clm = slurp("proprietary/firmware/cypress/wifi/cyfmac43455-sdio.clm_blob", &ml);
	assert(raven_sdio_owner_verify_firmware(0x4345, 6, "raspberrypi,4-model-b",
	    sums, sl, code, cl, nv, nl, clm, ml) == 0);
	assert(raven_sdio_owner_verify_firmware(0x4345, 9, "raspberrypi,4-model-b",
	    sums, sl, code, cl, nv, nl, clm, ml) != 0);
	clm[0] ^= 1;
	assert(raven_sdio_owner_verify_firmware(0x4345, 6, "raspberrypi,4-model-b",
	    sums, sl, code, cl, nv, nl, clm, ml) != 0);
	free(sums); free(code); free(nv); free(clm);

	/* 5. Regulatory gate: disabled when unset, stays disabled if rejected. */
	static struct bwfm_softc sc;
	memset(&sc, 0, sizeof(sc));
	sc.sc_if.if_softc = &sc;
	sc.sc_if.if_init = fake_init;
	sc.sc_if.if_start = fake_start;
	sc.sc_ic.ic_newstate = fake_newstate;
	rump_host_ifnet = &sc.sc_if;

	assert(raven_bwfm_set_country("us", 0) == EINVAL);
	assert(raven_bwfm_set_country("00", 0) == EINVAL);
	assert(raven_bwfm_set_country("USA", 0) == EINVAL);
	assert(raven_bwfm_set_country("DE", -1) == EINVAL);
	assert(raven_bwfm_set_country("DE", 1000) == EINVAL);
	assert(raven_bwfm_install_reg_gate() == 0);
	assert(!raven_bwfm_rf_enabled());
	assert(sc.sc_if.if_init(&sc.sc_if) == EPERM);
	assert(init_calls == 0);
	struct mbuf *m = rump_m_get(1, 0);
	IF_ENQUEUE(&sc.sc_if.if_snd, m);
	sc.sc_if.if_start(&sc.sc_if);
	assert(start_calls == 0 && sc.sc_if.if_oerrors == 1 && sc.sc_if.if_snd.ifq_len == 0);
	assert(sc.sc_ic.ic_newstate(&sc.sc_ic, IEEE80211_S_SCAN, 0) == EPERM);
	assert(newstate_calls == 0);
	assert(sc.sc_ic.ic_newstate(&sc.sc_ic, IEEE80211_S_INIT, 0) == 0);
	assert(newstate_calls == 1);

	/* Firmware rejects country -> RF remains disabled. */
	fwvar_result = EIO;
	assert(raven_bwfm_set_country("DE", 0) == 0);
	assert(raven_bwfm_install_reg_gate() == EIO);
	assert(!raven_bwfm_rf_enabled());
	assert(strcmp(last_fwvar, "country") == 0);
	assert(last_country_len == 12);
	assert(last_country_payload[0] == 'D' && last_country_payload[1] == 'E');
	assert(last_country_payload[8] == 'D' && last_country_payload[9] == 'E');
	assert(sc.sc_if.if_init(&sc.sc_if) == EPERM);

	/* A successful write is insufficient. Verify country and each channel. */
	fwvar_result = 0;
	sc.sc_io_type = BWFM_IO_TYPE_D11AC;
	sc.sc_ic.ic_channels[1].ic_freq = 2412;
	sc.sc_ic.ic_channels[1].ic_flags = IEEE80211_CHAN_2GHZ;
	wrong_country = true;
	chan_info = 3;
	assert(raven_bwfm_install_reg_gate() != 0 && !raven_bwfm_rf_enabled());
	wrong_country = false;
	for (unsigned bit = 3; bit <= 6; bit++) {
		chan_info = 3 | (1u << bit);
		assert(raven_bwfm_install_reg_gate() != 0 && !raven_bwfm_rf_enabled());
	}
	chan_info = 3;
	clm_failed = true;
	assert(raven_bwfm_install_reg_gate() != 0 && !raven_bwfm_rf_enabled());
	clm_failed = false;
	/* Never raise the existing firmware ceiling, even for an unrestricted
	 * channel with a higher maximum in the host database. */
	power = 4 * 15;
	assert(raven_bwfm_install_reg_gate() == 0);
	assert(power == 4 * 15);
	assert(power > 0 && power <= 4 * 20);
	assert(raven_bwfm_rf_enabled());
	assert(sc.sc_if.if_init(&sc.sc_if) == 0 && init_calls == 1);
	sc.sc_if.if_start(&sc.sc_if);
	assert(!start_calls);
	assert(sc.sc_ic.ic_newstate(&sc.sc_ic, IEEE80211_S_SCAN, 0) == 0);
	assert(scans == 1 && newstate_calls == 1);
	assert(sc.sc_ic.ic_newstate(&sc.sc_ic, IEEE80211_S_AUTH, 0) == EPERM);
	struct raven_sdmmc slot = { 0 };
	assert(bwfm_test_activate((const uint8_t *)"DE", 2, &slot) == EBUSY);
	assert(raven_bwfm_set_country("00", 0) == EINVAL);
	assert(bwfm_test_activate((const uint8_t *)"DE\0x", 4, &slot) == EINVAL);
	assert(bwfm_test_activate((const uint8_t *)"DE 1x", 5, &slot) == EINVAL);
	assert(!raven_bwfm_rf_enabled() && init_calls == 1);
	init_error = EIO;
	assert(bwfm_test_activate((const uint8_t *)"DE\n", 3, &slot) == EIO);
	assert(!raven_bwfm_rf_enabled() && init_calls == 2);
	init_error = 0;
	assert(bwfm_test_activate((const uint8_t *)"DE 1\r\n", 6, &slot) == 0);
	assert(raven_bwfm_rf_enabled() && init_calls == 3 && applied[4] == 1);
	online = true;
	bwfm_test_start(&slot);
	assert(start_calls == 1 && tx_work == 1 && dispatched == 0);

	/* No user country: keep the controller's existing domain untouched.
	 * Only an absent file permits world policy. Bad input still denies. */
	online = false;
	assert(raven_bwfm_set_country("00", 0) == EINVAL);
	unsigned writes = country_writes;
	assert(bwfm_test_activate((const uint8_t *)"", 0, &slot) == EINVAL);
	assert(!raven_bwfm_rf_enabled());
	memset(applied, 0, sizeof(applied));
	assert(bwfm_test_activate(NULL, 0, &slot) != 0 && !raven_bwfm_rf_enabled());
	memcpy(applied, "XY", 2);
	memcpy(applied + 8, "XY", 2);
	country_reads = 0;
	changed_default = true;
	assert(bwfm_test_activate(NULL, 0, &slot) != 0 && !raven_bwfm_rf_enabled());
	changed_default = false;
	chan_info = 3 | (1u << 5);
	assert(bwfm_test_activate(NULL, 0, &slot) != 0 && !raven_bwfm_rf_enabled());
	chan_info = 3;
	power = 4 * 30;
	assert(bwfm_test_activate(NULL, 0, &slot) == 0 && raven_bwfm_rf_enabled());
	assert(country_writes == writes && power > 0 && power <= 4 * (20 - 6));
	assert(raven_bwfm_channel(1) && !raven_bwfm_channel(12) && !raven_bwfm_channel(36));

	/* 6. cv_timedwait parameter must not collide with ieee80211_netbsd.h ticks macro. */
	kcondvar_t test_cv = { 0 };
	kmutex_t test_mtx = { 0 };
	mutex_init(&test_mtx, MUTEX_DEFAULT, IPL_NONE);
	mutex_enter(&test_mtx);
	assert(raven_bwfm_cv_timedwait(&test_cv, &test_mtx, 5) == EWOULDBLOCK);
	/* A queue notification only reports readiness. Consume the delivery
	 * before scheduling SDMMC work, including during control attach. */
	pending = 1;
	assert(bwfm_test_irq(&slot, test_irq) == 0);
	assert(pending == 0 && dispatched == 1 && completed == 1);
	assert(bwfm_test_irq(&slot, test_irq) == 0);
	assert(dispatched == 1 && completed == 1);
	pending = -EIO;
	assert(bwfm_test_irq(&slot, test_irq) == EIO);
	assert(dispatched == 1 && completed == 1);
	reply = &test_cv;
	pending = 1;
	assert(bwfm_test_control(&slot, test_irq, reply, &test_mtx) == 0);
	assert(pending == 0 && dispatched == 2 && completed == 2);
	reply = NULL;
	mutex_exit(&test_mtx);
	mutex_destroy(&test_mtx);

	/* 7. MGET and MGETHDR must retain m_type (bwfm_sdio uses MT_CONTROL),
	 * and negative m_adj must trim the tail without moving m_data. */
	struct mbuf *mc = NULL, *mh = NULL;
	MGET(mc, M_DONTWAIT, MT_CONTROL);
	assert(mc != NULL && mc->m_type == MT_CONTROL && (mc->m_flags & M_PKTHDR) == 0);
	m_freem(mc);
	MGETHDR(mh, M_DONTWAIT, MT_HEADER);
	assert(mh != NULL && mh->m_type == MT_HEADER && (mh->m_flags & M_PKTHDR) != 0);
	mh->m_len = mh->m_pkthdr.len = 20;
	void *orig_data = mh->m_data;
	m_adj(mh, -6);
	assert(mh->m_data == orig_data && mh->m_len == 14 && mh->m_pkthdr.len == 14);
	m_adj(mh, 4);
	assert(mh->m_data == (uint8_t *)orig_data + 4 && mh->m_len == 10 && mh->m_pkthdr.len == 10);
	m_freem(mh);

	printf("bwfm-host: pool_cache, firmload, cypress verify and regulatory gate passed\n");
	return 0;
}
