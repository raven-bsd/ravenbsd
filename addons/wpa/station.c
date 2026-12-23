/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Host glue for NetBSD's wpa_supplicant 2.11 RSN state machine. See
 * wpa_supplicant/ibss_rsn.c for the subset of callbacks used with PSK. */
#include "utils/includes.h"
#include "utils/common.h"
#include "utils/eloop.h"
#include "rsn_supp/wpa.h"
#include "crypto/sha1.h"

typedef int (*install_fn)(void *, unsigned, const u8 *, const u8 *);
typedef int (*tx_fn)(void *, const u8 *, size_t);
struct station {
    struct wpa_sm *sm;
    enum wpa_states state;
    u8 mac[6], bssid[6];
    bool failed, pairwise, group;
    tx_fn tx;
    /* These pointers are borrowed only during synchronous rx_eapol. */
    install_fn install;
    void *driver;
    u8 *reply;
    size_t len;
};

/* FullMAC needs ether_send to complete before the supplicant's following
 * set_key callback. Queue-based consumers continue to take the reply from
 * raven_wpa_rx and confirm it separately. */
void raven_wpa_set_tx(struct station *s, tx_fn tx) { s->tx = tx; }

/* Bound the complete exchange, including a final reply stalled by firmware.
 * The supplicant's completion callback precedes SDPCM TX confirmation. */
static void expired(void *ctx, void *unused) { ((struct station *)ctx)->failed = true; }
static void set_state(void *ctx, enum wpa_states state)
{
    struct station *s = ctx;
    if ((state == WPA_ASSOCIATED || state == WPA_4WAY_HANDSHAKE ||
         state == WPA_GROUP_HANDSHAKE) &&
        !eloop_is_timeout_registered(expired, s, NULL) &&
        eloop_register_timeout(10, 0, expired, s, NULL))
        s->failed = true;
    s->state = state;
}
int raven_wpa_failed(struct station *s) { return s->failed; }
void raven_wpa_sent(struct station *s) { eloop_cancel_timeout(expired, s, NULL); }
#ifdef RAVEN_SIMULATED_AP
int raven_wpa_expire(struct station *s)
{
    return eloop_deplete_timeout(0, 0, expired, s, NULL);
}
#endif
static enum wpa_states get_state(void *ctx) { return ((struct station *)ctx)->state; }
static void deauth(void *ctx, u16 reason) { ((struct station *)ctx)->failed = true; }
static void reconnect(void *ctx) { deauth(ctx, 0); }
static void cancel(void *ctx) {}
static void *network(void *ctx) { return ctx; }
static int bssid(void *ctx, u8 *addr) { os_memcpy(addr, ((struct station *)ctx)->bssid, 6); return 0; }
static int beacon(void *ctx) { return -1; } /* AP RSNE is mandatory at association. */
static int protect(void *ctx, const u8 *addr, int type, int key_type) { return 0; }

static u8 *allocate(void *ctx, u8 type, const void *data, u16 len,
                    size_t *total, void **body)
{
    struct ieee802_1x_hdr *hdr;
    *total = sizeof(*hdr) + len;
    hdr = os_zalloc(*total);
    if (!hdr) return NULL;
    hdr->version = 2;
    hdr->type = type;
    hdr->length = host_to_be16(len);
    if (body) *body = hdr + 1;
    if (data) os_memcpy(hdr + 1, data, len);
    return (u8 *)hdr;
}

static int send_frame(void *ctx, const u8 *dest, u16 proto, const u8 *data, size_t len)
{
    struct station *s = ctx;
    if (!s->reply || s->len || len > 1500 || proto != 0x888e ||
        os_memcmp(s->bssid, dest, 6)) return -1;
    os_memcpy(s->reply, dest, 6);
    os_memcpy(s->reply + 6, s->mac, 6);
    WPA_PUT_BE16(s->reply + 12, proto);
    os_memcpy(s->reply + 14, data, len);
    s->len = len + 14;
    if (s->tx && s->tx(s->driver, s->reply, s->len)) {
        s->failed = true;
        return -1;
    }
    return 0;
}

static int set_key(void *ctx, int link, enum wpa_alg alg, const u8 *addr,
                   int index, int tx, const u8 *seq, size_t nseq,
                   const u8 *key, size_t len, enum key_flag flags)
{
    struct station *s = ctx;
    if (s->failed || !s->install || alg != WPA_ALG_CCMP || len != 16 || !key || !seq ||
        nseq != 6 || !addr || link != -1) return -1;
    if (index == 0) {
        if (!(flags & KEY_FLAG_PAIRWISE) || !tx || os_memcmp(addr, s->bssid, 6)) return -1;
    } else if (index < 1 || index > 3 || !(flags & KEY_FLAG_GROUP) ||
               !is_broadcast_ether_addr(addr)) return -1;
    if (s->install(s->driver, index, key, seq)) {
        s->failed = true;
        return -1;
    }
    if (index == 0) s->pairwise = true;
    else s->group = true;
    return 0;
}

void raven_wpa_free(struct station *s)
{
    if (!s) return;
    wpa_sm_deinit(s->sm);
    eloop_cancel_timeout(expired, s, NULL);
    bin_clear_free(s, sizeof(*s));
}

int raven_wpa_psk(const char *pass, const u8 *ssid, size_t len, u8 *pmk)
{
    return pbkdf2_sha1(pass, ssid, len, 4096, pmk, PMK_LEN);
}

struct station *raven_wpa_new(const u8 *mac, const u8 *ap, const u8 *pmk,
                              const u8 *rsne, size_t len, u8 *ie, size_t *size)
{
    struct wpa_ie_data policy;
    if (wpa_parse_wpa_ie_rsn(rsne, len, &policy) ||
        policy.proto != WPA_PROTO_RSN || policy.group_cipher != WPA_CIPHER_CCMP ||
        policy.pairwise_cipher != WPA_CIPHER_CCMP || policy.key_mgmt != WPA_KEY_MGMT_PSK ||
        (policy.capabilities & WPA_CAPABILITY_MFPR)) return NULL;
    struct station *s = os_zalloc(sizeof(*s));
    struct wpa_sm_ctx *ctx = os_zalloc(sizeof(*ctx));
    if (!s || !ctx) { os_free(ctx); os_free(s); return NULL; }
    os_memcpy(s->mac, mac, 6);
    os_memcpy(s->bssid, ap, 6);
    *ctx = (struct wpa_sm_ctx) {
        .ctx = s, .set_state = set_state, .get_state = get_state,
        .deauthenticate = deauth, .reconnect = reconnect, .get_bssid = bssid,
        .set_key = set_key, .ether_send = send_frame, .alloc_eapol = allocate,
        .cancel_auth_timeout = cancel, .get_network_ctx = network,
        .get_beacon_ie = beacon, .mlme_setprotection = protect,
    };
    s->sm = wpa_sm_init(ctx);
    if (!s->sm) { os_free(ctx); os_free(s); return NULL; }
    wpa_sm_set_own_addr(s->sm, mac);
    wpa_sm_set_param(s->sm, WPA_PARAM_RSN_ENABLED, 1);
    wpa_sm_set_param(s->sm, WPA_PARAM_PROTO, WPA_PROTO_RSN);
    wpa_sm_set_param(s->sm, WPA_PARAM_PAIRWISE, WPA_CIPHER_CCMP);
    wpa_sm_set_param(s->sm, WPA_PARAM_GROUP, WPA_CIPHER_CCMP);
    wpa_sm_set_param(s->sm, WPA_PARAM_KEY_MGMT, WPA_KEY_MGMT_PSK);
    wpa_sm_set_pmk(s->sm, pmk, PMK_LEN, NULL, NULL);
    if (wpa_sm_set_assoc_wpa_ie_default(s->sm, ie, size) ||
        wpa_sm_set_ap_rsn_ie(s->sm, rsne, len)) {
        raven_wpa_free(s);
        return NULL;
    }
    set_state(s, WPA_ASSOCIATED);
    wpa_sm_notify_assoc(s->sm, ap);
    if (s->failed) {
        raven_wpa_free(s);
        return NULL;
    }
    return s;
}

int raven_wpa_rx(struct station *s, const u8 *frame, size_t len, u8 *reply,
                 void *driver, install_fn install, int *complete)
{
    s->reply = reply;
    s->len = 0;
    s->driver = driver;
    s->install = install;
    int ret = wpa_sm_rx_eapol(s->sm, s->bssid, frame, len, FRAME_ENCRYPTION_UNKNOWN);
    s->reply = NULL;
    s->driver = NULL;
    s->install = NULL;
    if (ret < 0 || s->failed) return -1;
    *complete = s->state == WPA_COMPLETED && s->pairwise && s->group;
    return (int)s->len;
}
