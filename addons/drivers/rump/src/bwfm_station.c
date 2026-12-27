/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Single-owner fullmac station. Use the donor's firmware scan and join
 * requests with synchronous BCDC replies for key operations. Never issue
 * firmware requests from the SDIO RX callback.
 */
#include "../include/raven_bwfm.h"
#include <sys/param.h>
#include <sys/endian.h>
#include <sys/device.h>
#include <net/if.h>
#include <net/if_ether.h>
#include <net/if_media.h>
#include <net80211/ieee80211_var.h>
#include <dev/ic/bwfmreg.h>
#include <dev/ic/bwfmvar.h>
#include <time.h>

extern int bwfm_fwvar_var_set_data(struct bwfm_softc *, const char *, void *, size_t);
extern int bwfm_fwvar_var_set_int(struct bwfm_softc *, const char *, uint32_t);
extern int bwfm_fwvar_cmd_set_int(struct bwfm_softc *, int, uint32_t);
extern int bwfm_fwvar_cmd_set_data(struct bwfm_softc *, int, void *, size_t);
extern int bwfm_fwvar_cmd_get_data(struct bwfm_softc *, int, void *, size_t);
extern int bwfm_fwvar_var_get_int(struct bwfm_softc *, const char *, uint32_t *);
extern bool raven_bwfm_eapol_ready(struct bwfm_softc *);
extern int raven_bwfm_eapol_tx(struct bwfm_softc *, const uint8_t *, size_t);
struct station;
extern void raven_wpa_set_tx(struct station *, int (*)(void *, const uint8_t *, size_t));
extern int eloop_init(void);
extern int raven_wpa_timers(void);
extern int raven_wpa_failed(struct station *);
extern void raven_wpa_sent(struct station *);
extern void raven_wpa_free(struct station *);
extern int raven_wpa_psk(const char *, const uint8_t *, size_t, uint8_t *);
extern struct station *raven_wpa_new(const uint8_t *, const uint8_t *,
    const uint8_t *, const uint8_t *, size_t, uint8_t *, size_t *);
extern int raven_wpa_rx(struct station *, const uint8_t *, size_t, uint8_t *,
    void *, int (*)(void *, unsigned, const uint8_t *, const uint8_t *), int *);

struct access_point {
	uint8_t bssid[6], ssid[BWFM_MAX_SSID_LEN], length;
	uint8_t rsne[257];
	uint16_t rsne_len, spec;
	int16_t rssi;
};

#define BWFM_PROFILE_LIMIT 16384
#define BWFM_PROFILE_MAX 32
#define BWFM_AUTO_RETRY_MS 30000

enum phase { IDLE, SCANNING, JOINING, AUTHENTICATING, ONLINE, FAILED, FAULT };
static struct {
	enum phase state;
	struct access_point aps[64], selected;
	size_t count;
	uint16_t sync, frequency;
	uint64_t deadline, auto_next;
	bool lost, associated, reconnect, ready, have_profile;
	bool auto_initialized, auto_connect, auto_attempted, auto_scan_done;
	bool save_on_success;
	unsigned keys;
	struct station *sm;
	uint8_t pmk[BWFM_WSEC_MAX_PSK_LEN];
	char pass[64];
	size_t pass_len;
	uint8_t incoming[ETHER_MAX_LEN], outgoing[ETHER_MAX_LEN];
	size_t inlen;
} wifi;

static int join_selected(void);
static void forget(void);
static void stop_auto(void);
static void auto_init(void);

static void
erase(void *ptr, size_t n)
{
	volatile uint8_t *p = ptr;
	while (n--)
		*p++ = 0;
}

static struct bwfm_softc *
radio(void)
{
	return rump_host_ifnet->if_softc;
}

/* D11AC chanspec encodes the centre channel and the index of the primary
 * 20 MHz subchannel. net80211's channel table is indexed by the latter's
 * IEEE number, not the centre of the wider channel. */
static unsigned
primary_channel(uint16_t spec)
{
	unsigned width = spec & BWFM_CHANSPEC_D11AC_BW_MASK;
	unsigned side = (spec & BWFM_CHANSPEC_D11AC_SB_MASK) >> BWFM_CHANSPEC_D11AC_SB_SHIFT;
	unsigned band = spec & BWFM_CHANSPEC_D11AC_BND_MASK;
	if (width < BWFM_CHANSPEC_D11AC_BW_20 || width > BWFM_CHANSPEC_D11AC_BW_160)
		return 0;
	unsigned parts = 1u << ((width - BWFM_CHANSPEC_D11AC_BW_20) >>
	    BWFM_CHANSPEC_D11AC_BW_SHIFT);
	if (side >= parts)
		return 0;
	unsigned ch = (spec & BWFM_CHANSPEC_CHAN_MASK) + 4 * side - 2 * (parts - 1);
	if (!ch || ch > IEEE80211_CHAN_MAX)
		return 0;
	unsigned flags = radio()->sc_ic.ic_channels[ch].ic_flags;
	if ((band == BWFM_CHANSPEC_D11AC_BND_2G && (flags & IEEE80211_CHAN_2GHZ)) ||
	    (band == BWFM_CHANSPEC_D11AC_BND_5G && (flags & IEEE80211_CHAN_5GHZ)))
		return ch;
	return 0;
}

bool
raven_bwfm_online(void)
{
	return wifi.state == ONLINE && !wifi.lost && raven_bwfm_rf_enabled() &&
	    (wifi.keys & 1) && (wifi.keys & ~1u);
}

static bool
record_ap(const uint8_t *data, size_t size)
{
	struct bwfm_bss_info bss;
	if (size < sizeof(bss))
		return false;
	memcpy(&bss, data, sizeof(bss));
	size_t n = le32toh(bss.length), off = le16toh(bss.ie_offset);
	size_t len = le32toh(bss.ie_length);
	uint16_t spec = le16toh(bss.chanspec);
	if (n > size || off < sizeof(bss) || off > n || len > n - off ||
	    !bss.ssid_len || bss.ssid_len > sizeof(bss.ssid) ||
	    (bss.bssid[0] & 1) || !memcmp(bss.bssid, "\0\0\0\0\0\0", 6) ||
	    !primary_channel(spec))
		return false;
	struct access_point ap = { .spec = spec, .length = bss.ssid_len,
	    .rssi = (int16_t)le16toh(bss.rssi) };
	memcpy(ap.ssid, bss.ssid, ap.length);
	memcpy(ap.bssid, bss.bssid, sizeof(ap.bssid));
	while (len) {
		if (len < 2 || data[off + 1] > len - 2)
			return false;
		size_t bytes = 2 + data[off + 1];
		if (data[off] == IEEE80211_ELEMID_RSN) {
			if (ap.rsne_len)
				return false;
			memcpy(ap.rsne, data + off, bytes);
			ap.rsne_len = bytes;
		}
		off += bytes;
		len -= bytes;
	}
	size_t i = 0;
	while (i < wifi.count && memcmp(wifi.aps[i].bssid, ap.bssid, 6))
		i++;
	if (i >= __arraycount(wifi.aps))
		return false;
	wifi.aps[i] = ap;
	if (i == wifi.count)
		wifi.count++;
	return true;
}

static int
send_eapol(void *ctx, const uint8_t *frame, size_t n)
{
	if (ctx != &wifi || wifi.lost || !raven_bwfm_rf_enabled())
		return EIO;
	return raven_bwfm_eapol_tx(radio(), frame, n);
}

static int
install_key(void *ctx, unsigned slot, const uint8_t *key, const uint8_t *seq)
{
	if (ctx != &wifi || slot > 3 || wifi.lost ||
	    (wifi.state != AUTHENTICATING && wifi.state != ONLINE) ||
	    !raven_bwfm_rf_enabled())
		return EPERM;
	struct bwfm_wsec_key request = {
		.index = htole32(slot), .len = htole32(16),
		.algo = htole32(BWFM_CRYPTO_ALGO_AES_CCM),
		.iv_initialized = htole32(1),
	};
	if (slot)
		request.flags = htole32(BWFM_WSEC_PRIMARY_KEY);
	else
		memcpy(request.ea, wifi.selected.bssid, sizeof(request.ea));
	memcpy(&request.rxiv.lo, seq, 2);
	memcpy(&request.rxiv.hi, seq + 2, 4);
	memcpy(request.data, key, 16);
	/* A rekey also needs the final EAPOL reply to reach SDIO. */
	wifi.state = AUTHENTICATING;
	wifi.keys &= ~(1u << slot);
	int error = bwfm_fwvar_var_set_data(radio(), "wsec_key", &request, sizeof(request));
	erase(&request, sizeof(request));
	/* A timed-out install may still have reached the controller. */
	wifi.keys |= 1u << slot;
	if (error || wifi.lost) {
		wifi.lost = true;
		return EIO;
	}
	return 0;
}

static int
remove_keys(void)
{
	for (unsigned i = 0; i < 4; i++) {
		if (!(wifi.keys & (1u << i)))
			continue;
		struct bwfm_wsec_key request = { .index = htole32(i) };
		if (i)
			request.flags = htole32(BWFM_WSEC_PRIMARY_KEY);
		else
			memcpy(request.ea, wifi.selected.bssid, sizeof(request.ea));
		if (bwfm_fwvar_var_set_data(radio(), "wsec_key", &request, sizeof(request)))
			wifi.state = FAULT;
		else
			wifi.keys &= ~(1u << i);
	}
	return wifi.keys ? EIO : 0;
}

static uint64_t
now_ms(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static int
stop_session(enum phase state)
{
	bool joined = wifi.sm != NULL;
	if (wifi.state != FAULT)
		wifi.state = state;
	if_link_state_change(rump_host_ifnet, LINK_STATE_DOWN);
	raven_wpa_free(wifi.sm);
	wifi.sm = NULL;
	wifi.inlen = 0;
	erase(wifi.incoming, sizeof(wifi.incoming));
	erase(wifi.outgoing, sizeof(wifi.outgoing));
	int removal = remove_keys();
	/* WLC_DISASSOC accepts an empty command. Try it even if firmware
	 * rejected key deletion; keep the fault latched in either case. */
	uint8_t empty = 0;
	if (joined && bwfm_fwvar_cmd_set_data(radio(), BWFM_C_DISASSOC, &empty, 0))
		wifi.state = FAULT;
	if (removal)
		wifi.state = FAULT;
	wifi.lost = wifi.associated = false;
	return wifi.state == FAULT ? EIO : 0;
}

static int
start_scan(void)
{
	if (!raven_bwfm_rf_enabled())
		return EPERM;
	/* NetBSD bwfm_scan: zero channel_num asks firmware to scan its
	 * permitted channels. Count attached channels only for the timeout. */
	struct bwfm_escan_params scan = {0};
	struct bwfm_scan_params *p = &scan.scan_params;
	unsigned n = 0;
	for (unsigned i = 1; i <= IEEE80211_CHAN_MAX; i++)
		if (radio()->sc_ic.ic_channels[i].ic_flags)
			n++;
	memset(p->bssid, 0xff, sizeof(p->bssid));
	p->bss_type = DOT11_BSSTYPE_ANY;
	p->scan_type = BWFM_SCANTYPE_PASSIVE;
	p->nprobes = UINT32_MAX;
	p->active_time = p->passive_time = p->home_time = UINT32_MAX;
	scan.version = htole32(BWFM_ESCAN_REQ_VERSION);
	scan.action = htole16(WL_ESCAN_ACTION_START);
	wifi.sync++;
	scan.sync_id = htole16(wifi.sync);
	wifi.count = 0;
	wifi.auto_scan_done = false;
	wifi.state = SCANNING;
	wifi.deadline = now_ms() + n * BWFM_DEFAULT_SCAN_PASSIVE_TIME + IEEE80211_TRANS_WAIT * 1000;
	if (bwfm_fwvar_cmd_set_int(radio(), BWFM_C_SET_PASSIVE_SCAN, 1) ||
	    bwfm_fwvar_var_set_data(radio(), "escan", &scan, sizeof(scan))) {
		wifi.state = FAILED;
		return EIO;
	}
	return 0;
}

static int
join_selected(void)
{
	struct access_point *ap = &wifi.selected;
	struct bwfm_softc *sc = radio();
	uint8_t ie[257];
	size_t len = sizeof(ie);
	if (!primary_channel(ap->spec) || !ap->rsne_len || !raven_bwfm_rf_enabled())
		return EPERM;
	if (!wifi.ready) {
		if (eloop_init())
			return EIO;
		wifi.ready = true;
	}
	wifi.sm = raven_wpa_new(sc->sc_ic.ic_myaddr, ap->bssid, wifi.pmk,
	    ap->rsne, ap->rsne_len, ie, &len);
	if (!wifi.sm)
		return EINVAL;
	raven_wpa_set_tx(wifi.sm, send_eapol);
	union {
		struct bwfm_ext_join_params req;
		uint8_t bytes[sizeof(struct bwfm_ext_join_params) + sizeof(uint16_t)];
	} join = {0};
	size_t bytes = sizeof(join.req);
	join.req.ssid.len = htole32(ap->length);
	memcpy(join.req.ssid.ssid, ap->ssid, ap->length);
	memcpy(join.req.assoc.bssid, ap->bssid, sizeof(ap->bssid));
	join.req.scan.scan_type = BWFM_SCANTYPE_DEFAULT;
	join.req.scan.nprobes = UINT32_MAX;
	join.req.scan.active_time = join.req.scan.passive_time = join.req.scan.home_time = UINT32_MAX;
	if (wifi.frequency) {
		/* brcmfmac channel_to_chanspec: direct the join scan to the
		 * primary 20 MHz channel even when the AP advertises VHT. */
		uint16_t spec = (ap->spec & BWFM_CHANSPEC_D11AC_BND_MASK) |
		    BWFM_CHANSPEC_D11AC_BW_20 | primary_channel(ap->spec);
		join.req.assoc.chanspec_num = htole32(1);
		join.req.assoc.chanspec_list[0] = htole16(spec);
		bytes += sizeof(uint16_t);
	}
	wifi.state = JOINING;
	wifi.associated = false;
	wifi.lost = false;
	wifi.deadline = now_ms() + IEEE80211_TRANS_WAIT * 1000;
	if (bwfm_fwvar_var_set_int(sc, "roam_off", 1) ||
	    bwfm_fwvar_var_set_data(sc, "wpaie", ie, len) ||
	    bwfm_fwvar_var_set_int(sc, "wpa_auth", BWFM_WPA_AUTH_WPA2_PSK) ||
	    bwfm_fwvar_var_set_int(sc, "wsec", BWFM_WSEC_AES) ||
	    bwfm_fwvar_var_set_int(sc, "auth", BWFM_AUTH_OPEN) ||
	    bwfm_fwvar_var_set_int(sc, "mfp", BWFM_MFP_NONE) ||
	    bwfm_fwvar_var_set_data(sc, "join", &join, bytes)) {
		stop_session(FAILED);
		return EIO;
	}
	return 0;
}

static size_t
format_ssid(const uint8_t *ssid, size_t length, char *out, size_t cap)
{
	size_t pos = 0;

	for (size_t i = 0; i < length; i++) {
		unsigned c = ssid[i];
		if (c >= 32 && c < 127 && c != '\\') {
			if (pos + 1 >= cap)
				return 0;
			out[pos++] = (char)c;
		} else {
			int n = snprintf(out + pos, cap - pos, "\\x%02x", c);
			if (n < 0 || pos + (size_t)n >= cap)
				return 0;
			pos += (size_t)n;
		}
	}
	if (pos >= cap)
		return 0;
	out[pos] = '\0';
	return pos;
}

static int
hex_nibble(char c)
{
	if (c >= '0' && c <= '9')
		return c - '0';
	if (c >= 'a' && c <= 'f')
		return c - 'a' + 10;
	if (c >= 'A' && c <= 'F')
		return c - 'A' + 10;
	return -1;
}

static int
profile_parse_line(const char *line, size_t len, uint8_t *ssid,
    size_t *ssid_len, char *pass, size_t *pass_len)
{
	while (len && line[len - 1] == '\r')
		len--;
	const char *tab = memchr(line, '\t', len);
	if (tab == NULL || tab == line)
		return -1;
	size_t hexlen = (size_t)(tab - line);
	if (hexlen < 2 || hexlen > 64 || (hexlen & 1) != 0)
		return -1;
	size_t slen = hexlen / 2;
	for (size_t i = 0; i < slen; i++) {
		int hi = hex_nibble(line[i * 2]);
		int lo = hex_nibble(line[i * 2 + 1]);
		if (hi < 0 || lo < 0)
			return -1;
		ssid[i] = (uint8_t)((hi << 4) | lo);
	}
	size_t plen = len - hexlen - 1;
	if (plen < 8 || plen > 63)
		return -1;
	const char *password = tab + 1;
	for (size_t i = 0; i < plen; i++) {
		unsigned char c = (unsigned char)password[i];
		if (c < 32 || c > 126) {
			erase(pass, plen);
			return -1;
		}
		pass[i] = (char)c;
	}
	pass[plen] = '\0';
	*ssid_len = slen;
	*pass_len = plen;
	return 0;
}

static int
auto_join(void)
{
	uint8_t *data = NULL;
	size_t len = 0;
	int err = raven_bwfm_profile_read(&data, &len);
	if (err == ENOENT)
		return 0;
	if (err != 0)
		return -1;
	struct access_point best;
	uint8_t best_ssid[BWFM_MAX_SSID_LEN];
	size_t best_ssid_len = 0;
	char best_pass[64] = {0};
	bool found = false;
	int best_rssi = -32768;
	size_t pos = 0;
	while (pos < len) {
		size_t end = pos;
		while (end < len && data[end] != '\n')
			end++;
		size_t line_len = end - pos;
		uint8_t ssid[BWFM_MAX_SSID_LEN];
		size_t ssid_len = 0;
		char pass[64] = {0};
		size_t pass_len = 0;
		if (line_len && data[pos] != '#' &&
		    profile_parse_line((const char *)data + pos, line_len, ssid,
		    &ssid_len, pass, &pass_len) == 0) {
			struct access_point *candidate = NULL;
			for (size_t i = 0; i < wifi.count; i++) {
				struct access_point *ap = &wifi.aps[i];
				if (ap->length != ssid_len || !ap->rsne_len ||
				    memcmp(ap->ssid, ssid, ssid_len))
					continue;
				if (candidate == NULL || ap->rssi > candidate->rssi)
					candidate = ap;
			}
			if (candidate != NULL && (!found || candidate->rssi > best_rssi)) {
				found = true;
				best = *candidate;
				best_rssi = candidate->rssi;
				best_ssid_len = ssid_len;
				memcpy(best_ssid, ssid, ssid_len);
				erase(best_pass, sizeof(best_pass));
				memcpy(best_pass, pass, pass_len);
			}
			erase(pass, sizeof(pass));
		} else {
			erase(pass, sizeof(pass));
		}
		pos = end < len ? end + 1 : len;
	}
	if (data != NULL)
		erase(data, len);
	raven_bwfm_profile_free(data, len);
	if (!found)
		return 0;
	if (raven_wpa_psk(best_pass, best_ssid, best_ssid_len, wifi.pmk) != 0) {
		erase(best_pass, sizeof(best_pass));
		forget();
		return -1;
	}
	erase(best_pass, sizeof(best_pass));
	wifi.selected = best;
	wifi.frequency = 0;
	wifi.reconnect = false;
	erase(wifi.pass, sizeof(wifi.pass));
	wifi.pass_len = 0;
	wifi.save_on_success = false;
	wifi.auto_attempted = true;
	if (join_selected() != 0) {
		forget();
		return -1;
	}
	wifi.have_profile = true;
	return 1;
}

static int
save_current_profile(void)
{
	if (!wifi.pass_len || !wifi.selected.length)
		return EINVAL;
	uint8_t *existing = NULL;
	size_t existing_len = 0;
	int err = raven_bwfm_profile_read(&existing, &existing_len);
	if (err == ENOENT) {
		existing = NULL;
		existing_len = 0;
		err = 0;
	}
	if (err != 0)
		return err;
	uint8_t *out = kmem_alloc(BWFM_PROFILE_LIMIT, KM_SLEEP);
	if (out == NULL) {
		if (existing != NULL) {
			if (existing_len)
				erase(existing, existing_len);
			raven_bwfm_profile_free(existing, existing_len);
		}
		return ENOMEM;
	}
	size_t out_len = 0;
	size_t pos = 0;
	size_t entries = 0;
	bool replaced = false;
	while (pos < existing_len) {
		size_t end = pos;
		while (end < existing_len && existing[end] != '\n')
			end++;
		size_t line_len = end - pos;
		if (line_len) {
			const char *line = (const char *)existing + pos;
			bool keep = true;
			if (line[0] != '#') {
				uint8_t ssid[BWFM_MAX_SSID_LEN];
				size_t ssid_len = 0;
				char pass[64];
				size_t pass_len = 0;
				if (profile_parse_line(line, line_len, ssid, &ssid_len,
				    pass, &pass_len) != 0) {
					err = EINVAL;
					goto done;
				}
				if (ssid_len == wifi.selected.length &&
				    memcmp(ssid, wifi.selected.ssid, ssid_len) == 0) {
					keep = false;
					replaced = true;
				} else {
					entries++;
				}
				erase(pass, sizeof(pass));
			}
			if (keep) {
				if (out_len + line_len + 1 > BWFM_PROFILE_LIMIT) {
					err = E2BIG;
					goto done;
				}
				memcpy(out + out_len, line, line_len);
				out_len += line_len;
				out[out_len++] = '\n';
			}
		}
		pos = end < existing_len ? end + 1 : existing_len;
	}
	if (!replaced && entries >= BWFM_PROFILE_MAX) {
		err = E2BIG;
		goto done;
	}
	static const char hex[] = "0123456789abcdef";
	if (out_len + wifi.selected.length * 2 + 1 + wifi.pass_len + 1 >
	    BWFM_PROFILE_LIMIT) {
		err = E2BIG;
		goto done;
	}
	for (size_t i = 0; i < wifi.selected.length; i++) {
		out[out_len++] = (uint8_t)hex[wifi.selected.ssid[i] >> 4];
		out[out_len++] = (uint8_t)hex[wifi.selected.ssid[i] & 0x0f];
	}
	out[out_len++] = '\t';
	memcpy(out + out_len, wifi.pass, wifi.pass_len);
	out_len += wifi.pass_len;
	out[out_len++] = '\n';
	err = raven_bwfm_profile_write(out, out_len);
done:
	if (existing != NULL) {
		if (existing_len)
			erase(existing, existing_len);
		raven_bwfm_profile_free(existing, existing_len);
	}
	if (out_len)
		erase(out, out_len);
	kmem_free(out, BWFM_PROFILE_LIMIT);
	return err;
}

static int
delete_saved_profile(const uint8_t *ssid, size_t ssid_len)
{
	if (ssid == NULL || !ssid_len || ssid_len > BWFM_MAX_SSID_LEN)
		return EINVAL;
	uint8_t *existing = NULL;
	size_t existing_len = 0;
	int err = raven_bwfm_profile_read(&existing, &existing_len);
	if (err == ENOENT)
		return 0;
	if (err != 0)
		return err;
	uint8_t *out = kmem_alloc(BWFM_PROFILE_LIMIT, KM_SLEEP);
	if (out == NULL) {
		if (existing != NULL) {
			if (existing_len)
				erase(existing, existing_len);
			raven_bwfm_profile_free(existing, existing_len);
		}
		return ENOMEM;
	}
	size_t out_len = 0;
	size_t pos = 0;
	bool found = false;
	while (pos < existing_len) {
		size_t end = pos;
		while (end < existing_len && existing[end] != '\n')
			end++;
		size_t line_len = end - pos;
		if (line_len) {
			const char *line = (const char *)existing + pos;
			bool keep = true;
			if (line[0] != '#') {
				uint8_t saved[BWFM_MAX_SSID_LEN];
				size_t saved_len = 0;
				char pass[64];
				size_t pass_len = 0;
				if (profile_parse_line(line, line_len, saved,
				    &saved_len, pass, &pass_len) != 0) {
					err = EINVAL;
					goto done;
				}
				if (saved_len == ssid_len &&
				    memcmp(saved, ssid, saved_len) == 0) {
					found = true;
					keep = false;
				}
				erase(pass, sizeof(pass));
			}
			if (keep) {
				if (out_len + line_len + 1 > BWFM_PROFILE_LIMIT) {
					err = E2BIG;
					goto done;
				}
				memcpy(out + out_len, line, line_len);
				out_len += line_len;
				out[out_len++] = '\n';
			}
		}
		pos = end < existing_len ? end + 1 : existing_len;
	}
	if (found)
		err = raven_bwfm_profile_write(out, out_len);
done:
	if (existing != NULL) {
		if (existing_len)
			erase(existing, existing_len);
		raven_bwfm_profile_free(existing, existing_len);
	}
	if (out_len)
		erase(out, out_len);
	kmem_free(out, BWFM_PROFILE_LIMIT);
	return err;
}

static void
auto_init(void)
{
	if (wifi.auto_initialized)
		return;
	wifi.auto_initialized = true;
	uint8_t *data = NULL;
	size_t len = 0;
	int err = raven_bwfm_profile_read(&data, &len);
	if (err == 0) {
		wifi.auto_connect = len > 0;
		if (data != NULL) {
			erase(data, len);
			raven_bwfm_profile_free(data, len);
		}
	} else {
		if (err != ENOENT)
			rump_host_printf("bwfm: saved profiles unavailable error=%d\n",
			    err);
		wifi.auto_connect = false;
	}
	wifi.auto_scan_done = false;
	wifi.auto_next = 0;
}

static void
scan_finished(bool success)
{
	wifi.state = success ? IDLE : FAILED;
	wifi.auto_scan_done = success && wifi.auto_connect;
	if (wifi.auto_connect && !success)
		wifi.auto_next = now_ms() + BWFM_AUTO_RETRY_MS;
}

static void
scan_event(const uint8_t *data, size_t size, uint32_t status)
{
	struct bwfm_escan_results res;
	if (wifi.state != SCANNING)
		return;
	/* ESCAN completion can be an event with no result payload. Only
	 * partial events contain mandatory scan records. */
	if (!size && status != BWFM_E_STATUS_PARTIAL) {
		scan_finished(status == BWFM_E_STATUS_SUCCESS);
		return;
	}
	if (size < sizeof(res))
		return;
	memcpy(&res, data, sizeof(res));
	if (le16toh(res.sync_id) != wifi.sync)
		return;
	if (status != BWFM_E_STATUS_PARTIAL) {
		scan_finished(status == BWFM_E_STATUS_SUCCESS);
		return;
	}
	size_t len = le32toh(res.buflen);
	if (len > size || len < sizeof(res))
		return;
	size_t pos = sizeof(res);
	for (unsigned i = 0; i < le16toh(res.bss_count); i++) {
		struct bwfm_bss_info bss;
		if (len - pos < sizeof(bss))
			return;
		memcpy(&bss, data + pos, sizeof(bss));
		size_t n = le32toh(bss.length);
		if (n < sizeof(bss) || n > len - pos)
			return;
		record_ap(data + pos, n);
		pos += n;
	}
}

/* Bound the capture to one EAPOL packet; callbacks can run while waiting
 * for a synchronous control reply. All state-machine work happens in poll. */
void
raven_bwfm_receive(struct bwfm_softc *sc, struct mbuf *m)
{
	const uint8_t *p = mtod(m, const uint8_t *);
	size_t n = m->m_len;
	if (n < ETHER_HDR_LEN || n > ETHER_MAX_LEN)
		goto drop;
	uint16_t type = (uint16_t)p[12] << 8 | p[13];
	if (type == BWFM_ETHERTYPE_LINK_CTL) {
		struct bwfm_event ev;
		if (n < sizeof(ev))
			goto drop;
		memcpy(&ev, p, sizeof(ev));
		if (memcmp(ev.hdr.oui, BWFM_BRCM_OUI, sizeof(ev.hdr.oui)) ||
		    ntohs(ev.hdr.usr_subtype) != BWFM_BRCM_SUBTYPE_EVENT ||
		    ntohl(ev.msg.datalen) > n - sizeof(ev) || ev.msg.ifidx)
			goto drop;
		uint32_t kind = ntohl(ev.msg.event_type), status = ntohl(ev.msg.status);
		if (kind == BWFM_E_ESCAN_RESULT)
			scan_event(p + sizeof(ev), ntohl(ev.msg.datalen), status);
		else if (wifi.sm && kind == BWFM_E_SET_SSID && wifi.state == JOINING) {
			wifi.associated = status == BWFM_E_STATUS_SUCCESS;
			wifi.lost |= !wifi.associated;
		} else if (wifi.sm && (kind == BWFM_E_DEAUTH || kind == BWFM_E_DISASSOC ||
		    (kind == BWFM_E_LINK && !(ntohs(ev.msg.flags) & 1))))
			wifi.lost = true;
	} else if (type == 0x888e) {
		if (wifi.sm && n >= ETHER_HDR_LEN + 4 &&
		    !memcmp(p + 6, wifi.selected.bssid, 6) &&
		    !memcmp(p, sc->sc_ic.ic_myaddr, 6) && !wifi.inlen) {
			wifi.inlen = n - ETHER_HDR_LEN;
			memcpy(wifi.incoming, p + ETHER_HDR_LEN, wifi.inlen);
		}
	} else if (raven_bwfm_online()) {
		bwfm_rx(sc, m);
		return;
	}
drop:
	m_freem(m);
}

void
raven_bwfm_poll(void)
{
	uint64_t now = now_ms();
	auto_init();
	if (wifi.state == SCANNING && now >= wifi.deadline) {
		wifi.state = FAILED;
		wifi.auto_scan_done = false;
		if (wifi.auto_connect)
			wifi.auto_next = now + BWFM_AUTO_RETRY_MS;
	}
	if (wifi.auto_connect && !wifi.sm && wifi.state == IDLE &&
	    wifi.auto_scan_done) {
		/* Never issue firmware requests from the SDIO RX callback that
		 * records scan completion; join from the owner's poll loop. */
		wifi.auto_scan_done = false;
		int result = auto_join();
		if (result == 0) {
			wifi.auto_next = now + BWFM_AUTO_RETRY_MS;
		} else if (result < 0) {
			stop_auto();
		}
	}
	if (wifi.auto_connect && !wifi.sm && now >= wifi.auto_next &&
	    ((wifi.state == IDLE && !wifi.auto_scan_done) ||
	    (wifi.state == FAILED && !wifi.auto_attempted && !wifi.auto_scan_done))) {
		if (!raven_bwfm_rf_enabled())
			(void)raven_bwfm_activate();
		if (!raven_bwfm_rf_enabled() || start_scan() != 0)
			wifi.auto_next = now + BWFM_AUTO_RETRY_MS;
	}
	if (!wifi.sm)
		return;
	if (wifi.lost || !raven_bwfm_rf_enabled() || raven_wpa_timers() ||
	    raven_wpa_failed(wifi.sm))
		goto fail;
	if (wifi.state == JOINING) {
		if (now_ms() >= wifi.deadline)
			goto fail;
		if (!wifi.associated)
			return;
		uint8_t peer[6] = {0};
		uint32_t spec = 0;
		if (bwfm_fwvar_cmd_get_data(radio(), BWFM_C_GET_BSSID, peer, sizeof(peer)) ||
		    memcmp(peer, wifi.selected.bssid, 6) ||
		    bwfm_fwvar_var_get_int(radio(), "chanspec", &spec) ||
		    primary_channel(spec) != primary_channel(wifi.selected.spec) || wifi.lost)
			goto fail;
		wifi.state = AUTHENTICATING;
	}
	if (wifi.inlen) {
		/* Do not advance the RSN machine while SDPCM lacks credits.
		 * M4 must leave SDIO before the PTK is installed, whereas the
		 * group handshake installs its GTK before sending the reply. */
		if (!raven_bwfm_eapol_ready(radio()))
			return;
		int complete = 0;
		int reply = raven_wpa_rx(wifi.sm, wifi.incoming, wifi.inlen,
		    wifi.outgoing, &wifi, install_key, &complete);
		erase(wifi.incoming, wifi.inlen);
		wifi.inlen = 0;
		erase(wifi.outgoing, sizeof(wifi.outgoing));
		if (reply < 0 || (size_t)reply > sizeof(wifi.outgoing) ||
		    wifi.lost || raven_wpa_failed(wifi.sm))
			goto fail;
		if (reply && complete && (wifi.keys & 1) && (wifi.keys & ~1u)) {
			raven_wpa_sent(wifi.sm);
			wifi.state = ONLINE;
			wifi.reconnect = false;
			wifi.auto_connect = false;
			wifi.auto_attempted = false;
			wifi.auto_scan_done = false;
			if (wifi.save_on_success) {
				int error = save_current_profile();
				if (error != 0)
					rump_host_printf("bwfm: profile save failed error=%d\n",
					    error);
				wifi.save_on_success = false;
				erase(wifi.pass, sizeof(wifi.pass));
				wifi.pass_len = 0;
			}
			if (rump_host_ifnet->if_link_state != LINK_STATE_UP)
				if_link_state_change(rump_host_ifnet, LINK_STATE_UP);
		}
	}
	return;
fail: ;
	/* One fresh exchange on carrier loss. Authentication failures stay
	 * closed and require explicit user input. */
	bool retry = wifi.state == ONLINE && wifi.lost && !wifi.reconnect;
	stop_auto();
	wifi.auto_scan_done = false;
	wifi.save_on_success = false;
	erase(wifi.pass, sizeof(wifi.pass));
	wifi.pass_len = 0;
	if (!stop_session(FAILED) && retry) {
		wifi.reconnect = true;
		(void)join_selected();
	}
}

bool
raven_bwfm_access(const char *node, uint32_t euid, bool direct)
{
	if (!strcmp(node, "manage"))
		return euid == 0;
	return !*node || !strcmp(node, "/") || direct;
}

static void
clear_pending(void)
{
	wifi.save_on_success = false;
	erase(wifi.pass, sizeof(wifi.pass));
	wifi.pass_len = 0;
}

static void
stop_auto(void)
{
	wifi.auto_connect = false;
	wifi.auto_attempted = false;
	wifi.auto_scan_done = false;
}

/* The private station keeps only the active derived key in memory. Saved
 * networks live in the root-owned 0600 profile file. */
static void
forget(void)
{
	erase(wifi.pmk, sizeof(wifi.pmk));
	erase(&wifi.selected, sizeof(wifi.selected));
	wifi.frequency = 0;
	wifi.have_profile = false;
	clear_pending();
}

int
raven_bwfm_command(const uint8_t *cmd, size_t n)
{
	if (!cmd || !n)
		return EINVAL;
	auto_init();
	stop_auto();
	if (n == 1 && *cmd == 'D') {
		clear_pending();
		return stop_session(IDLE);
	}
	if (*cmd == 'F') {
		uint8_t target[BWFM_MAX_SSID_LEN];
		size_t target_len = 0;
		if (n == 1) {
			if (wifi.have_profile && wifi.selected.length) {
				target_len = wifi.selected.length;
				memcpy(target, wifi.selected.ssid, target_len);
			}
		} else {
			if (n < 2 || !cmd[1] || cmd[1] > BWFM_MAX_SSID_LEN ||
			    n != 2u + cmd[1])
				return EINVAL;
			target_len = cmd[1];
			memcpy(target, cmd + 2, target_len);
		}
		clear_pending();
		bool active = target_len && wifi.have_profile &&
		    wifi.selected.length == target_len &&
		    !memcmp(wifi.selected.ssid, target, target_len);
		int result = 0;
		if (active) {
			result = stop_session(IDLE);
			forget();
		}
		if (target_len) {
			int delete_error = delete_saved_profile(target, target_len);
			if (!result)
				result = delete_error;
		}
		return result;
	}
	if (wifi.state == FAULT)
		return EIO;
	if (wifi.sm || wifi.state == SCANNING)
		return EBUSY;
	if (n == 1 && *cmd == 'S') {
		clear_pending();
		if (!raven_bwfm_rf_enabled()) {
			int error = raven_bwfm_activate();
			if (error)
				return error;
		}
		return start_scan();
	}
	if (!raven_bwfm_rf_enabled())
		return EPERM;
	if (n == 1 && *cmd == 'R') {
		clear_pending();
		return wifi.have_profile ? join_selected() : ENOENT;
	}
	if (*cmd != 'C' || n < 3 || !cmd[1] || cmd[1] > 32 ||
	    cmd[2] < 8 || cmd[2] > 63)
		return EINVAL;
	size_t end = 3u + cmd[1] + cmd[2];
	uint16_t frequency = 0;
	if (n != end) {
		if (n != end + 2)
			return EINVAL;
		frequency = cmd[end] | ((uint16_t)cmd[end + 1] << 8);
		if (!frequency)
			return EINVAL;
	}
	const uint8_t *ssid = cmd + 3;
	const uint8_t *password = ssid + cmd[1];
	for (unsigned i = 0; i < cmd[2]; i++)
		if (password[i] < 32 || password[i] > 126)
			return EINVAL;
	const struct access_point *chosen = NULL;
	for (size_t i = 0; i < wifi.count; i++) {
		struct access_point *ap = &wifi.aps[i];
		if (frequency && radio()->sc_ic.ic_channels[primary_channel(ap->spec)].ic_freq != frequency)
			continue;
		if (ap->length == cmd[1] && !memcmp(ap->ssid, ssid, cmd[1]) &&
		    ap->rsne_len && (!chosen || ap->rssi > chosen->rssi))
			chosen = ap;
	}
	if (!chosen)
		return ENOENT;
	forget();
	char pass[64] = {0};
	memcpy(pass, password, cmd[2]);
	int error = raven_wpa_psk(pass, ssid, cmd[1], wifi.pmk);
	erase(pass, sizeof(pass));
	if (error)
		return EIO;
	wifi.selected = *chosen;
	wifi.frequency = frequency;
	wifi.reconnect = false;
	memcpy(wifi.pass, password, cmd[2]);
	wifi.pass_len = cmd[2];
	wifi.save_on_success = true;
	error = join_selected();
	if (error) {
		forget();
		return error;
	}
	wifi.have_profile = true;
	return 0;
}

int
raven_bwfm_status(char *out, size_t cap, size_t *written)
{
	static const char *const states[] = {
		"idle", "scanning", "associating", "authenticating", "connected",
		"failed", "controller fault"
	};
	if (!out || !written)
		return EINVAL;
	int n = snprintf(out, cap, "%s\n", raven_bwfm_rf_enabled() ?
	    states[wifi.state] : "RF disabled");
	if (n < 0 || (size_t)n >= cap)
		return EOVERFLOW;
	size_t used = n;
	if (wifi.state == ONLINE) {
		unsigned ch = primary_channel(wifi.selected.spec);
		n = snprintf(out + used, cap - used, "ch %u\t%u MHz\n",
		    ch, (unsigned)radio()->sc_ic.ic_channels[ch].ic_freq);
		if (n < 0 || (size_t)n >= cap - used)
			return EOVERFLOW;
		used += n;
	}
	if (wifi.have_profile && wifi.selected.length) {
		char name[4 * BWFM_MAX_SSID_LEN + 1];
		if (format_ssid(wifi.selected.ssid, wifi.selected.length,
		    name, sizeof(name))) {
			n = snprintf(out + used, cap - used, "ssid\t%s\n", name);
			if (n < 0 || (size_t)n >= cap - used)
				return EOVERFLOW;
			used += n;
		}
	}
	if (wifi.state == IDLE) {
		for (size_t i = 0; i < wifi.count; i++) {
			const struct access_point *ap = &wifi.aps[i];
			char name[4 * BWFM_MAX_SSID_LEN + 1];
			if (!format_ssid(ap->ssid, ap->length, name, sizeof(name)))
				continue;
			unsigned ch = primary_channel(ap->spec);
			n = snprintf(out + used, cap - used, "%s\t%d dBm\tch %u\t%u MHz\t%s\n",
			    name, (int)ap->rssi, ch, (unsigned)radio()->sc_ic.ic_channels[ch].ic_freq,
			    ap->rsne_len ? "RSN" : "unsupported");
			if (n < 0 || (size_t)n >= cap - used)
				return EOVERFLOW;
			used += n;
		}
	}
	uint8_t *data = NULL;
	size_t len = 0;
	if (raven_bwfm_profile_read(&data, &len) == 0) {
		size_t pos = 0;
		while (pos < len) {
			size_t end = pos;
			while (end < len && data[end] != '\n')
				end++;
			size_t line_len = end - pos;
			if (line_len && data[pos] != '#') {
				uint8_t ssid[BWFM_MAX_SSID_LEN];
				size_t ssid_len = 0;
				char pass[64];
				size_t pass_len = 0;
				if (profile_parse_line((const char *)data + pos,
				    line_len, ssid, &ssid_len, pass, &pass_len) == 0) {
					erase(pass, sizeof(pass));
					char name[4 * BWFM_MAX_SSID_LEN + 1];
					if (format_ssid(ssid, ssid_len, name,
					    sizeof(name))) {
						n = snprintf(out + used, cap - used,
						    "saved\t%s\n", name);
						if (n < 0 || (size_t)n >= cap - used) {
							if (len)
								erase(data, len);
							raven_bwfm_profile_free(data, len);
							return EOVERFLOW;
						}
						used += n;
					}
				} else {
					erase(pass, sizeof(pass));
				}
			}
			pos = end < len ? end + 1 : len;
		}
		if (data != NULL) {
			if (len)
				erase(data, len);
			raven_bwfm_profile_free(data, len);
		}
	}
	*written = used;
	return 0;
}
