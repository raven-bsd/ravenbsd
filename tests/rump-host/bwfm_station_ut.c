/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
#include <assert.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../../addons/drivers/rump/src/bwfm_station.c"

#undef malloc
#undef free

static struct bwfm_softc device;
struct ifnet *rump_host_ifnet = &device.sc_if;
static uint8_t profile_data[BWFM_PROFILE_LIMIT];
static size_t profile_length;
static bool profile_present;

void *kmem_alloc(size_t n, int flags) { (void)flags; return malloc(n); }
void kmem_free(void *ptr, size_t n) { (void)n; free(ptr); }
int raven_bwfm_profile_read(uint8_t **out, size_t *out_len)
{
	if (!profile_present)
		return ENOENT;
	uint8_t *copy = kmem_alloc(profile_length ? profile_length : 1, KM_SLEEP);
	assert(copy != NULL);
	if (profile_length)
		memcpy(copy, profile_data, profile_length);
	*out = copy;
	*out_len = profile_length;
	return 0;
}
int raven_bwfm_profile_write(const uint8_t *data, size_t len)
{
	assert(len <= sizeof(profile_data));
	if (len)
		memcpy(profile_data, data, len);
	profile_length = len;
	profile_present = true;
	return 0;
}
void raven_bwfm_profile_free(uint8_t *buf, size_t len) { (void)len; free(buf); }
void rump_host_printf(const char *fmt, ...) { (void)fmt; }
static int key_error;
static struct bwfm_wsec_key captured;
static int send_result;
static bool policy_ok = true;
static unsigned link;
static bool completed;
static int activation_error;
static unsigned activation_calls;
static unsigned disassociations;
static bool accept_rsn;
static unsigned join_step;
static unsigned target;
static int (*send_frame)(void *, const uint8_t *, size_t);
static unsigned tx_count, rx_count, key_writes;

void raven_wpa_set_tx(struct station *s, int (*tx)(void *, const uint8_t *, size_t))
{
	send_frame = tx;
}

bool raven_bwfm_eapol_ready(struct bwfm_softc *s) { return send_result != EAGAIN; }

int raven_bwfm_activate(void)
{
	activation_calls++;
	policy_ok = activation_error == 0;
	return activation_error;
}

int raven_wpa_psk(const char *p, const uint8_t *s, size_t n, uint8_t *key)
{
	assert(!strcmp(p, "12345678") && n == 3 && !memcmp(s, "a\0b", n));
	memset(key, 1, 32);
	return 0;
}

int raven_wpa_timers(void) { return 0; }
int raven_wpa_failed(struct station *s) { return 0; }
void raven_wpa_sent(struct station *s) { completed = true; }
void raven_wpa_free(struct station *s) {}
int eloop_init(void) { return 0; }
struct station *raven_wpa_new(const uint8_t *a, const uint8_t *b, const uint8_t *c,
    const uint8_t *d, size_t n, uint8_t *ie, size_t *len)
{
	if (!accept_rsn)
		return NULL;
	assert(n <= *len);
	memcpy(ie, d, n);
	*len = n;
	return (struct station *)&device;
}
int raven_wpa_rx(struct station *s, const uint8_t *f, size_t n, uint8_t *r,
    void *d, int (*k)(void *, unsigned, const uint8_t *, const uint8_t *), int *c)
{
	uint8_t key[16] = {1}, seq[] = {1,2,3,4,5,6};
	rx_count++;
	/* NetBSD wpa_supplicant requests M4 before installing the PTK. */
	if (send_frame && send_frame(d, r, 32))
		return -1;
	if (k(d, 0, key, seq) || k(d, 1, key, seq))
		return -1;
	*c = 1;
	return 32;
}
int bwfm_fwvar_var_set_int(struct bwfm_softc *s, const char *k, uint32_t v)
{
	static const char *names[] = {"roam_off", "wpa_auth", "wsec", "auth", "mfp"};
	static const uint32_t values[] = {1, BWFM_WPA_AUTH_WPA2_PSK, BWFM_WSEC_AES,
	    BWFM_AUTH_OPEN, BWFM_MFP_NONE};
	assert(join_step < __arraycount(names) && !strcmp(names[join_step], k));
	assert(v == values[join_step++]);
	return 0;
}
int bwfm_fwvar_cmd_set_int(struct bwfm_softc *s, int k, uint32_t v) { return 0; }
int bwfm_fwvar_cmd_set_data(struct bwfm_softc *s, int k, void *p, size_t n)
{
	assert(k == BWFM_C_DISASSOC && n == 0);
	disassociations++;
	return 0;
}
int bwfm_fwvar_cmd_get_data(struct bwfm_softc *s, int k, void *p, size_t n)
{
	assert(k == BWFM_C_GET_BSSID && n == 6);
	memcpy(p, wifi.aps[target].bssid, n);
	return 0;
}
int bwfm_fwvar_var_get_int(struct bwfm_softc *s, const char *k, uint32_t *p)
{
	assert(!strcmp(k, "chanspec"));
	*p = wifi.aps[target].spec;
	return 0;
}
int raven_bwfm_eapol_tx(struct bwfm_softc *s, const uint8_t *data, size_t n)
{
	tx_count++;
	return send_result;
}
void if_link_state_change(struct ifnet *ifp, int state) { link = state; }

int
bwfm_fwvar_var_set_data(struct bwfm_softc *sc, const char *name, void *p, size_t n)
{
	if (!strcmp(name, "escan")) {
		struct bwfm_escan_params *scan = p;
		assert(scan->scan_params.scan_type == BWFM_SCANTYPE_PASSIVE);
		assert(n == sizeof(*scan) && !scan->scan_params.channel_num);
		assert(scan->scan_params.nprobes == UINT32_MAX);
		return 0;
	}
	if (!strcmp(name, "wpaie")) {
		assert(join_step == 1 && n == 4 && !memcmp(p, wifi.aps[0].rsne, n));
		return 0;
	}
	if (!strcmp(name, "join")) {
		struct bwfm_ext_join_params *req = p;
		assert(join_step == 5 && n == sizeof(*req) + (target ? 2 : 0));
		assert(req->scan.scan_type == BWFM_SCANTYPE_DEFAULT && req->scan.nprobes == UINT32_MAX);
		assert(!memcmp(req->assoc.bssid, wifi.aps[target].bssid, 6));
		assert(le32toh(req->assoc.chanspec_num) == (target ? 1 : 0));
		if (target)
			assert(le16toh(req->assoc.chanspec_list[0]) ==
			    (BWFM_CHANSPEC_D11AC_BND_5G | BWFM_CHANSPEC_D11AC_BW_20 | 36));
		assert(le32toh(req->ssid.len) == 3 && !memcmp(req->ssid.ssid, "a\0b", 3));
		return 0;
	}
	assert(sc == &device && !strcmp(name, "wsec_key") && n == sizeof(captured));
	memcpy(&captured, p, n);
	if (captured.len)
		key_writes++;
	return key_error;
}

bool raven_bwfm_rf_enabled(void) { return policy_ok; }

int
main(void)
{
	device.sc_if.if_softc = &device;
	device.sc_io_type = BWFM_IO_TYPE_D11AC;
	device.sc_ic.ic_channels[1].ic_flags = IEEE80211_CHAN_2GHZ;
	device.sc_ic.ic_channels[1].ic_freq = 2412;
	device.sc_ic.ic_channels[36].ic_flags = IEEE80211_CHAN_5GHZ;
	device.sc_ic.ic_channels[36].ic_freq = 5180;
	policy_ok = false;
	activation_error = EPERM;
	const uint8_t scan = 'S';
	assert(raven_bwfm_command(&scan, 1) == EPERM && activation_calls == 1);
	assert(wifi.state == IDLE && !policy_ok);
	activation_error = 0;
	assert(raven_bwfm_command(&scan, 1) == 0 && activation_calls == 2);
	assert(wifi.state == SCANNING && policy_ok);
	struct bwfm_escan_results stale = { .sync_id = htole16(wifi.sync - 1) };
	scan_event((const uint8_t *)&stale, sizeof(stale), BWFM_E_STATUS_SUCCESS);
	assert(wifi.state == SCANNING);
	scan_event(NULL, 0, BWFM_E_STATUS_PARTIAL);
	assert(wifi.state == SCANNING);
	scan_event(NULL, 0, BWFM_E_STATUS_SUCCESS);
	assert(wifi.state == IDLE);
	assert(raven_bwfm_command(&scan, 1) == 0 && activation_calls == 2);
	scan_event(NULL, 0, BWFM_E_STATUS_ABORT);
	assert(wifi.state == FAILED);
	assert(raven_bwfm_command(&scan, 1) == 0);
	scan_event(NULL, 0, BWFM_E_STATUS_SUCCESS);
	struct bwfm_bss_info bss = {
		.bssid = {2,3,4,5,6,7}, .ssid_len = 3, .ssid = {'a',0,'b'},
		.chanspec = 0x1001, .ie_offset = sizeof(bss), .ie_length = 4,
		.length = sizeof(bss) + 4
	};
	uint8_t row[sizeof(bss) + 4];
	memcpy(row, &bss, sizeof(bss));
	memcpy(row + sizeof(bss), "\x30\x02\x01\x00", 4);
	assert(!record_ap(row, sizeof(row) - 1));
	assert(record_ap(row, sizeof(row)) && wifi.count == 1);
	assert(wifi.aps[0].length == 3 && !memcmp(wifi.aps[0].ssid, "a\0b", 3));
	bss.chanspec = BWFM_CHANSPEC_D11AC_BND_5G | BWFM_CHANSPEC_D11AC_BW_80 | 42;
	bss.ctl_ch = 36;
	memcpy(row, &bss, sizeof(bss));
	assert(record_ap(row, sizeof(row)) && wifi.count == 1);
	bss.chanspec = 0x1001;
	bss.ctl_ch = 0;
	memcpy(row, &bss, sizeof(bss));
	assert(record_ap(row, sizeof(row)));
	uint8_t command[] = "C\x03\x08" "a\0b12345678";
	assert(raven_bwfm_command(command, sizeof(command) - 2) == EINVAL);
	assert(raven_bwfm_command(command, sizeof(command) - 1) != 0);
	assert(!wifi.sm && !wifi.pmk[0]);
	assert(!raven_bwfm_access("manage", 1000, true));
	assert(!raven_bwfm_access("ring", 0, false));
	assert(raven_bwfm_access("manage", 0, false));
	assert(raven_bwfm_access("ring", 0, true));
	row[sizeof(bss) + 1] = 9;
	assert(!record_ap(row, sizeof(row)));
	row[sizeof(bss) + 1] = 2;
	bss.chanspec = 0x1002;
	memcpy(row, &bss, sizeof(bss));
	assert(!record_ap(row, sizeof(row)) && wifi.count == 1);
	accept_rsn = true;
	assert(raven_bwfm_command(command, sizeof(command) - 1) == 0);
	assert(wifi.state == JOINING && !raven_bwfm_online());
	wifi.associated = true;
	raven_bwfm_poll();
	assert(wifi.state == AUTHENTICATING && !raven_bwfm_online());
	assert(raven_bwfm_command((const uint8_t *)"F", 1) == 0);
	bss.chanspec = BWFM_CHANSPEC_D11AC_BND_5G | BWFM_CHANSPEC_D11AC_BW_80 | 42;
	bss.bssid[5]++;
	bss.rssi = htole16((uint16_t)-70);
	memcpy(row, &bss, sizeof(bss));
	assert(record_ap(row, sizeof(row)) && wifi.count == 2);
	uint8_t pinned[] = "C\x03\x08" "a\0b12345678\x00\x00";
	assert(raven_bwfm_command(pinned, sizeof(pinned) - 1) == EINVAL);
	pinned[sizeof(pinned) - 3] = 1;
	assert(raven_bwfm_command(pinned, sizeof(pinned) - 1) == ENOENT && !wifi.sm);
	pinned[sizeof(pinned) - 3] = 0x3c;
	pinned[sizeof(pinned) - 2] = 0x14;
	target = 1;
	join_step = 0;
	assert(raven_bwfm_command(pinned, sizeof(pinned) - 1) == 0);
	assert(wifi.state == JOINING && wifi.selected.spec == wifi.aps[1].spec);
	assert(raven_bwfm_command((const uint8_t *)"D", 1) == 0);
	join_step = 0;
	assert(raven_bwfm_command((const uint8_t *)"R", 1) == 0);
	wifi.associated = true;
	raven_bwfm_poll();
	assert(wifi.state == AUTHENTICATING);
	uint8_t key[16] = {1}, seq[] = {1,2,3,4,5,6};
	wifi.inlen = 32;
	send_result = EAGAIN;
	raven_bwfm_poll();
	assert(!rx_count && !key_writes && !tx_count && wifi.inlen == 32);
	assert(!completed && !raven_bwfm_online() && link != LINK_STATE_UP);
	send_result = 0;
	raven_bwfm_poll();
	assert(rx_count == 1 && key_writes == 2 && tx_count == 1 && !wifi.inlen);
	assert(completed && raven_bwfm_online() && link == LINK_STATE_UP);
	assert(install_key(&wifi, 0, key, seq) == 0);
	assert(captured.rxiv.hi == 0x06050403 && captured.rxiv.lo == 0x0201);
	assert(!memcmp(captured.ea, bss.bssid, 6) && captured.iv_initialized);
	assert(!raven_bwfm_online());
	assert(install_key(&wifi, 2, key, seq) == 0);
	wifi.inlen = 32;
	send_result = EAGAIN;
	raven_bwfm_poll();
	assert(!raven_bwfm_online());
	send_result = 0;
	raven_bwfm_poll();
	assert(raven_bwfm_online());
	policy_ok = false;
	raven_bwfm_poll();
	assert(wifi.sm == NULL && !wifi.keys && !raven_bwfm_online() && link == LINK_STATE_DOWN);
	assert(install_key(&wifi, 0, key, seq) != 0);
	policy_ok = true;
	join_step = 0;
	assert(raven_bwfm_command((const uint8_t *)"R", 1) == 0);
	wifi.associated = true;
	wifi.inlen = 32;
	send_result = EIO;
	unsigned previous = key_writes;
	raven_bwfm_poll();
	assert(wifi.state == FAILED && !wifi.keys && key_writes == previous);
	assert(!raven_bwfm_online() && link == LINK_STATE_DOWN);
	wifi.state = AUTHENTICATING;
	wifi.sm = (struct station *)&device;
	key_error = EIO;
	assert(install_key(&wifi, 1, key, seq) != 0 && !raven_bwfm_online());
	assert(stop_session(IDLE) != 0 && wifi.state == FAULT);
	assert(disassociations == 5 && wifi.keys != 0);
	assert(remove_keys() != 0 && wifi.state == FAULT);
	assert(install_key(&wifi, 1, key, seq) != 0);
	assert(!raven_bwfm_online());
	puts("bwfm station: scan bounds, binary SSID, channel, RSC and key failures passed");
}
