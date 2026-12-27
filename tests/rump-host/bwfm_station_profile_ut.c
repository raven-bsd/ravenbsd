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
static int profile_write_error;
static int psk_error;
static char last_psk_pass[64];
static uint8_t last_psk_ssid[BWFM_MAX_SSID_LEN];
static size_t last_psk_ssid_len;
static bool rf_enabled;
static unsigned activation_calls;
static int activation_error;
static unsigned scan_calls;
static unsigned join_calls;
static unsigned disassociations;
static unsigned key_writes;
static unsigned rx_count;
static unsigned join_stage;
static int join_step_ok;
static int link_state;
static int tx_result;
static int (*send_frame)(void *, const uint8_t *, size_t);

void *kmem_alloc(size_t n, int flags)
{
	(void)flags;
	return malloc(n);
}

void kmem_free(void *ptr, size_t n)
{
	(void)n;
	free(ptr);
}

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
	if (profile_write_error)
		return profile_write_error;
	assert(len <= sizeof(profile_data));
	if (len)
		memcpy(profile_data, data, len);
	profile_length = len;
	profile_present = true;
	return 0;
}

void raven_bwfm_profile_free(uint8_t *buf, size_t len)
{
	(void)len;
	free(buf);
}

void rump_host_printf(const char *fmt, ...)
{
	(void)fmt;
}

void raven_wpa_set_tx(struct station *s, int (*tx)(void *, const uint8_t *, size_t))
{
	(void)s;
	send_frame = tx;
}

bool raven_bwfm_eapol_ready(struct bwfm_softc *s)
{
	(void)s;
	return true;
}

int raven_bwfm_activate(void)
{
	activation_calls++;
	if (activation_error == 0)
		rf_enabled = true;
	return activation_error;
}

int raven_wpa_psk(const char *p, const uint8_t *s, size_t n, uint8_t *key)
{
	size_t plen = strlen(p);
	assert(plen < sizeof(last_psk_pass));
	memcpy(last_psk_pass, p, plen + 1);
	memcpy(last_psk_ssid, s, n);
	last_psk_ssid_len = n;
	if (psk_error)
		return psk_error;
	memset(key, 0x5a, 32);
	return 0;
}

int raven_wpa_timers(void) { return 0; }
int raven_wpa_failed(struct station *s) { (void)s; return 0; }
void raven_wpa_sent(struct station *s) { (void)s; }
void raven_wpa_free(struct station *s) { (void)s; }
int eloop_init(void) { return 0; }

struct station *raven_wpa_new(const uint8_t *own, const uint8_t *peer,
    const uint8_t *pmk, const uint8_t *rsne, size_t rsne_len, uint8_t *ie,
    size_t *ie_len)
{
	(void)own;
	(void)peer;
	(void)pmk;
	assert(rsne_len == 4 && *ie_len >= rsne_len);
	memcpy(ie, rsne, rsne_len);
	*ie_len = rsne_len;
	return (struct station *)&device;
}

int raven_wpa_rx(struct station *s, const uint8_t *f, size_t n, uint8_t *r,
    void *d, int (*install)(void *, unsigned, const uint8_t *, const uint8_t *),
    int *complete)
{
	uint8_t key[16] = {1}, seq[] = {1, 2, 3, 4, 5, 6};
	(void)s;
	(void)f;
	(void)n;
	rx_count++;
	if (send_frame && send_frame(d, r, 32))
		return -1;
	if (install(d, 0, key, seq) || install(d, 1, key, seq))
		return -1;
	*complete = 1;
	return 32;
}

int bwfm_fwvar_var_set_int(struct bwfm_softc *s, const char *key, uint32_t value)
{
	static const char *const names[] = {
		"roam_off", "wpa_auth", "wsec", "auth", "mfp"
	};
	static const uint32_t values[] = {
		1, BWFM_WPA_AUTH_WPA2_PSK, BWFM_WSEC_AES,
		BWFM_AUTH_OPEN, BWFM_MFP_NONE
	};
	(void)s;
	if (!strcmp(key, "roam_off"))
		join_stage = 0;
	if (join_stage >= __arraycount(names) ||
	    strcmp(names[join_stage], key) || values[join_stage] != value) {
		join_step_ok = 0;
		return EIO;
	}
	join_stage++;
	return 0;
}

int bwfm_fwvar_cmd_set_int(struct bwfm_softc *s, int key, uint32_t value)
{
	(void)s;
	assert(key == BWFM_C_SET_PASSIVE_SCAN && value == 1);
	return 0;
}

int bwfm_fwvar_cmd_set_data(struct bwfm_softc *s, int key, void *data, size_t len)
{
	(void)s;
	(void)data;
	assert(key == BWFM_C_DISASSOC && len == 0);
	disassociations++;
	return 0;
}

int bwfm_fwvar_cmd_get_data(struct bwfm_softc *s, int key, void *data, size_t len)
{
	(void)s;
	assert(key == BWFM_C_GET_BSSID && len == 6);
	memcpy(data, wifi.selected.bssid, len);
	return 0;
}

int bwfm_fwvar_var_get_int(struct bwfm_softc *s, const char *key, uint32_t *value)
{
	(void)s;
	assert(!strcmp(key, "chanspec"));
	*value = wifi.selected.spec;
	return 0;
}

int raven_bwfm_eapol_tx(struct bwfm_softc *s, const uint8_t *data, size_t len)
{
	(void)s;
	(void)data;
	(void)len;
	return tx_result;
}

void if_link_state_change(struct ifnet *ifp, int state)
{
	(void)ifp;
	link_state = state;
}

int bwfm_fwvar_var_set_data(struct bwfm_softc *sc, const char *name, void *data,
    size_t len)
{
	if (!strcmp(name, "escan")) {
		struct bwfm_escan_params *scan = data;
		assert(len == sizeof(*scan));
		assert(scan->scan_params.scan_type == BWFM_SCANTYPE_PASSIVE);
		scan_calls++;
		return 0;
	}
	if (!strcmp(name, "wpaie")) {
		assert(join_stage == 1);
		assert(len == wifi.selected.rsne_len);
		assert(!memcmp(data, wifi.selected.rsne, len));
		return 0;
	}
	if (!strcmp(name, "join")) {
		struct bwfm_ext_join_params *req = data;
		assert(join_stage == 5);
		assert(le32toh(req->ssid.len) == wifi.selected.length);
		assert(!memcmp(req->ssid.ssid, wifi.selected.ssid,
		    wifi.selected.length));
		assert(!memcmp(req->assoc.bssid, wifi.selected.bssid, 6));
		assert(len == sizeof(*req));
		join_calls++;
		return 0;
	}
	assert(sc == &device && !strcmp(name, "wsec_key") &&
	    len == sizeof(struct bwfm_wsec_key));
	struct bwfm_wsec_key *key = data;
	if (key->len)
		key_writes++;
	return 0;
}

bool raven_bwfm_rf_enabled(void)
{
	return rf_enabled;
}

static void
reset_world(void)
{
	memset(&wifi, 0, sizeof(wifi));
	memset(&device, 0, sizeof(device));
	memset(profile_data, 0, sizeof(profile_data));
	device.sc_if.if_softc = &device;
	device.sc_io_type = BWFM_IO_TYPE_D11AC;
	device.sc_ic.ic_channels[1].ic_flags = IEEE80211_CHAN_2GHZ;
	device.sc_ic.ic_channels[1].ic_freq = 2412;
	device.sc_ic.ic_channels[6].ic_flags = IEEE80211_CHAN_2GHZ;
	device.sc_ic.ic_channels[6].ic_freq = 2437;
	device.sc_ic.ic_channels[36].ic_flags = IEEE80211_CHAN_5GHZ;
	device.sc_ic.ic_channels[36].ic_freq = 5180;
	rump_host_ifnet = &device.sc_if;
	profile_length = 0;
	profile_present = false;
	profile_write_error = 0;
	psk_error = 0;
	memset(last_psk_pass, 0, sizeof(last_psk_pass));
	memset(last_psk_ssid, 0, sizeof(last_psk_ssid));
	last_psk_ssid_len = 0;
	rf_enabled = true;
	activation_calls = 0;
	activation_error = 0;
	scan_calls = 0;
	join_calls = 0;
	disassociations = 0;
	key_writes = 0;
	rx_count = 0;
	join_stage = 0;
	join_step_ok = 1;
	link_state = 0;
	tx_result = 0;
	send_frame = NULL;
}

static void
profile_clear(void)
{
	profile_present = true;
	profile_length = 0;
}

static void
profile_add(const char *ssid, const char *password)
{
	static const char hex[] = "0123456789abcdef";
	size_t slen = strlen(ssid);
	size_t plen = strlen(password);
	assert(slen > 0 && slen <= BWFM_MAX_SSID_LEN);
	assert(profile_length + slen * 2 + plen + 2 <= sizeof(profile_data));
	for (size_t i = 0; i < slen; i++) {
		profile_data[profile_length++] =
		    (uint8_t)hex[(uint8_t)ssid[i] >> 4];
		profile_data[profile_length++] =
		    (uint8_t)hex[(uint8_t)ssid[i] & 0x0f];
	}
	profile_data[profile_length++] = '\t';
	memcpy(profile_data + profile_length, password, plen);
	profile_length += plen;
	profile_data[profile_length++] = '\n';
	profile_present = true;
}

static bool
profile_has_line(const char *ssid, const char *password)
{
	static const char hex[] = "0123456789abcdef";
	char line[256];
	size_t pos = 0;
	size_t slen = strlen(ssid);
	size_t plen = strlen(password);
	assert(slen * 2 + plen + 2 < sizeof(line));
	for (size_t i = 0; i < slen; i++) {
		line[pos++] = hex[(uint8_t)ssid[i] >> 4];
		line[pos++] = hex[(uint8_t)ssid[i] & 0x0f];
	}
	line[pos++] = '\t';
	memcpy(line + pos, password, plen);
	pos += plen;
	line[pos++] = '\n';
	if (pos > profile_length)
		return false;
	for (size_t i = 0; i + pos <= profile_length; i++)
		if (!memcmp(profile_data + i, line, pos))
			return true;
	return false;
}

static void
add_row(uint8_t *row, const char *ssid, const uint8_t bssid[6], uint16_t spec,
    int rssi)
{
	struct bwfm_bss_info bss = {
		.bssid = {0},
		.ssid_len = (uint8_t)strlen(ssid),
		.chanspec = htole16(spec),
		.rssi = htole16((uint16_t)rssi),
		.ie_offset = sizeof(bss),
		.ie_length = 4,
		.length = sizeof(bss) + 4,
	};
	assert(strlen(ssid) <= BWFM_MAX_SSID_LEN);
	memcpy(bss.bssid, bssid, 6);
	memcpy(bss.ssid, ssid, bss.ssid_len);
	memcpy(row, &bss, sizeof(bss));
	memcpy(row + sizeof(bss), "\x30\x02\x01\x00", 4);
}

static void
add_ap(const char *ssid, const uint8_t bssid[6], uint16_t spec, int rssi)
{
	uint8_t row[sizeof(struct bwfm_bss_info) + 4];
	add_row(row, ssid, bssid, spec, rssi);
	assert(record_ap(row, sizeof(row)));
}

struct scan_ap {
	const char *ssid;
	uint8_t bssid[6];
	uint16_t spec;
	int rssi;
};

static void
feed_scan(const struct scan_ap *aps, size_t count)
{
	size_t row_len = sizeof(struct bwfm_bss_info) + 4;
	size_t total = sizeof(struct bwfm_escan_results) + count * row_len;
	uint8_t *data = calloc(1, total);
	assert(data != NULL);
	struct bwfm_escan_results header = {
		.buflen = htole32((uint32_t)total),
		.sync_id = htole16(wifi.sync),
		.bss_count = htole16((uint16_t)count),
	};
	memcpy(data, &header, sizeof(header));
	size_t pos = sizeof(header);
	for (size_t i = 0; i < count; i++) {
		add_row(data + pos, aps[i].ssid, aps[i].bssid, aps[i].spec,
		    aps[i].rssi);
		pos += row_len;
	}
	scan_event(data, total, BWFM_E_STATUS_PARTIAL);
	free(data);
	scan_event(NULL, 0, BWFM_E_STATUS_SUCCESS);
}

static int
connect_command(const char *ssid, const char *password)
{
	uint8_t packet[100];
	size_t slen = strlen(ssid), plen = strlen(password);
	assert(3 + slen + plen <= sizeof(packet));
	packet[0] = 'C';
	packet[1] = (uint8_t)slen;
	packet[2] = (uint8_t)plen;
	memcpy(packet + 3, ssid, slen);
	memcpy(packet + 3 + slen, password, plen);
	return raven_bwfm_command(packet, 3 + slen + plen);
}

static int
forget_command(const char *ssid)
{
	uint8_t packet[100];
	size_t slen = strlen(ssid);
	assert(2 + slen <= sizeof(packet));
	packet[0] = 'F';
	packet[1] = (uint8_t)slen;
	memcpy(packet + 2, ssid, slen);
	return raven_bwfm_command(packet, 2 + slen);
}

static void
complete_online(void)
{
	assert(join_step_ok && join_stage >= 2);
	wifi.associated = true;
	raven_bwfm_poll();
	assert(wifi.state == AUTHENTICATING);
	wifi.inlen = 32;
	uint64_t before_keys = key_writes;
	raven_bwfm_poll();
	assert(wifi.state == ONLINE && raven_bwfm_online());
	assert(key_writes >= before_keys + 2 && rx_count >= 1);
}

static bool
status_contains(const char *needle)
{
	char status[32768];
	size_t written = 0;
	assert(raven_bwfm_status(status, sizeof(status), &written) == 0);
	assert(written < sizeof(status));
	status[written] = '\0';
	return strstr(status, needle) != NULL;
}

int
main(void)
{
	const uint8_t alpha_bssid[6] = {2, 2, 2, 2, 2, 1};
	const uint8_t beta_bssid[6] = {2, 2, 2, 2, 2, 2};
	const uint8_t broken_bssid[6] = {2, 2, 2, 2, 2, 3};
	const uint16_t spec_1 = 0x1001;
	const uint16_t spec_36 = BWFM_CHANSPEC_D11AC_BND_5G |
	    BWFM_CHANSPEC_D11AC_BW_20 | 36;

	/* 1. A failed attempt never writes a profile. */
	reset_world();
	add_ap("Broken", broken_bssid, spec_1, -40);
	assert(connect_command("Broken", "brokenpass") == 0);
	wifi.lost = true;
	raven_bwfm_poll();
	assert(wifi.state == FAILED && !profile_present && !profile_length);

	/* 2. Successful connections save one line per SSID; disconnect keeps it,
	 * forget removes only the selected saved profile. */
	reset_world();
	add_ap("Alpha", alpha_bssid, spec_1, -60);
	assert(connect_command("Alpha", "alpha-pass") == 0);
	assert(wifi.state == JOINING && !profile_present);
	complete_online();
	assert(profile_present && profile_length > 0);
	assert(profile_has_line("Alpha", "alpha-pass"));
	assert(!profile_has_line("Broken", "brokenpass"));

	uint8_t disconnect = 'D';
	assert(raven_bwfm_command(&disconnect, 1) == 0);
	assert(wifi.state == IDLE && wifi.have_profile);
	assert(profile_has_line("Alpha", "alpha-pass"));
	assert(status_contains("ssid\tAlpha\n"));
	assert(status_contains("saved\tAlpha\n"));

	add_ap("Beta", beta_bssid, spec_1, -45);
	assert(connect_command("Beta", "beta-pass") == 0);
	complete_online();
	assert(profile_has_line("Alpha", "alpha-pass"));
	assert(profile_has_line("Beta", "beta-pass"));
	assert(status_contains("ssid\tBeta\n"));
	assert(status_contains("saved\tAlpha\n") &&
	    status_contains("saved\tBeta\n"));

	/* Forgetting a different saved network leaves the active connection alone. */
	assert(forget_command("Alpha") == 0);
	assert(wifi.state == ONLINE && wifi.have_profile);
	assert(!profile_has_line("Alpha", "alpha-pass"));
	assert(profile_has_line("Beta", "beta-pass"));
	assert(!status_contains("saved\tAlpha\n"));

	/* Legacy forget removes the active saved profile and disconnects. */
	uint8_t forget = 'F';
	assert(raven_bwfm_command(&forget, 1) == 0);
	assert(wifi.state == IDLE && !wifi.have_profile && profile_present);
	assert(profile_length == 0);
	assert(!status_contains("saved\tBeta\n") && !status_contains("ssid\t"));

	/* Disconnect retains a profile for Reconnect. */
	reset_world();
	add_ap("Alpha", alpha_bssid, spec_1, -60);
	assert(connect_command("Alpha", "alpha-pass") == 0);
	complete_online();
	assert(raven_bwfm_command(&disconnect, 1) == 0);
	assert(raven_bwfm_command((const uint8_t *)"R", 1) == 0);
	assert(wifi.state == JOINING && wifi.have_profile);
	assert(raven_bwfm_command(&disconnect, 1) == 0);

	/* 3. Boot auto-connect picks the strongest visible saved network and never
	 * issues join requests from scan callback context. */
	reset_world();
	rf_enabled = false;
	profile_clear();
	profile_add("Alpha", "alpha-pass");
	profile_add("Beta", "beta-pass");
	raven_bwfm_poll();
	assert(activation_calls == 1 && rf_enabled);
	assert(wifi.state == SCANNING && scan_calls == 1 && !wifi.sm);
	const struct scan_ap boot_aps[] = {
		{ "Alpha", {2, 2, 2, 2, 2, 1}, spec_1, -70 },
		{ "Beta", {2, 2, 2, 2, 2, 2}, spec_36, -40 },
		{ "Other", {2, 2, 2, 2, 2, 9}, spec_1, -20 },
	};
	feed_scan(boot_aps, __arraycount(boot_aps));
	assert(wifi.state == IDLE && !wifi.sm && join_calls == 0);
	raven_bwfm_poll();
	assert(wifi.state == JOINING && wifi.sm != NULL && join_calls == 1);
	assert(wifi.selected.length == 4 && !memcmp(wifi.selected.ssid, "Beta", 4));
	assert(last_psk_ssid_len == 4 && !memcmp(last_psk_ssid, "Beta", 4));
	assert(!strcmp(last_psk_pass, "beta-pass"));
	complete_online();
	assert(wifi.state == ONLINE && link_state == LINK_STATE_UP);
	assert(status_contains("connected\n"));
	assert(status_contains("ssid\tBeta\n"));
	assert(status_contains("saved\tAlpha\n") &&
	    status_contains("saved\tBeta\n"));
	/* Auto-connect must not rewrite the saved file. */
	assert(profile_has_line("Alpha", "alpha-pass"));
	assert(profile_has_line("Beta", "beta-pass"));

	/* 4. With no matching AP at boot, rescan later and connect when it appears. */
	reset_world();
	profile_clear();
	profile_add("Gamma", "gamma-pass");
	raven_bwfm_poll();
	assert(wifi.state == SCANNING && scan_calls == 1);
	const struct scan_ap unrelated[] = {
		{ "Delta", {2, 2, 2, 2, 2, 6}, spec_1, -35 },
	};
	feed_scan(unrelated, __arraycount(unrelated));
	raven_bwfm_poll();
	assert(wifi.state == IDLE && !wifi.sm && join_calls == 0);
	assert(scan_calls == 1 && wifi.auto_connect && !wifi.auto_scan_done);
	/* Simulate the retry interval elapsing. */
	wifi.auto_next = 0;
	raven_bwfm_poll();
	assert(wifi.state == SCANNING && scan_calls == 2);
	const struct scan_ap later[] = {
		{ "Gamma", {2, 2, 2, 2, 2, 5}, spec_1, -55 },
	};
	feed_scan(later, __arraycount(later));
	assert(wifi.state == IDLE && !wifi.sm);
	raven_bwfm_poll();
	assert(wifi.state == JOINING && join_calls == 1);
	assert(wifi.selected.length == 5 &&
	    !memcmp(wifi.selected.ssid, "Gamma", 5));
	assert(!strcmp(last_psk_pass, "gamma-pass"));
	complete_online();
	assert(wifi.state == ONLINE);

	/* 5. Scan failure also schedules a retry instead of giving up. */
	reset_world();
	profile_clear();
	profile_add("Gamma", "gamma-pass");
	raven_bwfm_poll();
	assert(wifi.state == SCANNING && scan_calls == 1);
	scan_event(NULL, 0, BWFM_E_STATUS_ABORT);
	assert(wifi.state == FAILED && wifi.auto_connect && !wifi.auto_scan_done);
	raven_bwfm_poll();
	assert(wifi.state == FAILED && scan_calls == 1);
	wifi.auto_next = 0;
	raven_bwfm_poll();
	assert(wifi.state == SCANNING && scan_calls == 2);

	/* 6. A failed profile write never erases the connection or leaks a pass. */
	reset_world();
	add_ap("Alpha", alpha_bssid, spec_1, -60);
	profile_write_error = EIO;
	assert(connect_command("Alpha", "alpha-pass") == 0);
	complete_online();
	assert(wifi.state == ONLINE && !profile_present);
	assert(!wifi.pass_len);

	puts("bwfm station profile: save-on-success, strongest auto-connect, disconnect, forget and retry passed");
	return 0;
}
