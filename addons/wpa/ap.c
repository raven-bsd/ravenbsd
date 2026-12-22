/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Test-only, one in-memory hostapd BSS. Never linked by the station build. */
/* Access the same GTK timer callback without enabling CONFIG_TESTING_OPTIONS. */
#include "ap/wpa_auth.c"

struct ap {
    struct wpa_authenticator *auth;
    struct wpa_state_machine *sta;
    u8 mac[6], client[6], pmk[32], keys[4][16];
    bool installed[4], authorized, rejected, failed;
    u8 frame[1514];
    size_t len;
};

static const u8 *psk(void *ctx, const u8 *addr, const u8 *p2p, const u8 *prev,
                     size_t *len, int *vlan)
{
    struct ap *a = ctx;
    if (prev || os_memcmp(addr, a->client, 6)) return NULL;
    if (len) *len = sizeof(a->pmk);
    if (vlan) *vlan = 0;
    return a->pmk;
}

static int send_frame(void *ctx, const u8 *addr, const u8 *data, size_t len, int enc)
{
    struct ap *a = ctx;
    if (a->len || len > 1500 || os_memcmp(addr, a->client, 6)) return -1;
    os_memcpy(a->frame, addr, 6);
    os_memcpy(a->frame + 6, a->mac, 6);
    WPA_PUT_BE16(a->frame + 12, 0x888e);
    os_memcpy(a->frame + 14, data, len);
    a->len = len + 14;
    return 0;
}

static int set_key(void *ctx, int vlan, enum wpa_alg alg, const u8 *addr,
                   int idx, u8 *key, size_t len, enum key_flag flags)
{
    struct ap *a = ctx;
    if (idx < 0 || idx > 3) return -1;
    if (alg == WPA_ALG_NONE) {
        a->installed[idx] = false;
        forced_memzero(a->keys[idx], 16);
        return 0;
    }
    if (alg != WPA_ALG_CCMP || len != 16) return -1;
    os_memcpy(a->keys[idx], key, len);
    a->installed[idx] = true;
    return 0;
}

static void port(void *ctx, const u8 *addr, wpa_eapol_variable var, int val)
{
    if (var == WPA_EAPOL_authorized) ((struct ap *)ctx)->authorized = val;
}
static void reject(void *ctx, const u8 *addr) { ((struct ap *)ctx)->rejected = true; }
static void close_port(void *ctx, const u8 *addr, u16 why) { ((struct ap *)ctx)->failed = true; }
static int each(void *ctx, int (*cb)(struct wpa_state_machine *, void *), void *data)
{
    struct ap *a = ctx;
    return a->sta ? cb(a->sta, data) : 0;
}

void raven_ap_free(struct ap *a)
{
    if (a->sta) wpa_auth_sta_deinit(a->sta);
    a->sta = NULL;
    if (a->auth) wpa_deinit(a->auth);
    bin_clear_free(a, sizeof(*a));
}

struct ap *raven_ap_new(const u8 *mac, const u8 *client, const u8 *pmk, u8 *ie, size_t *len)
{
    static const struct wpa_auth_callbacks callbacks = {
        .set_eapol = port, .get_psk = psk, .psk_failure_report = reject,
        .set_key = set_key, .send_eapol = send_frame, .for_each_sta = each,
        .disconnect = close_port,
    };
    struct wpa_auth_config conf = {
        .wpa = WPA_PROTO_RSN, .wpa_key_mgmt = WPA_KEY_MGMT_PSK,
        .wpa_pairwise = WPA_CIPHER_CCMP, .rsn_pairwise = WPA_CIPHER_CCMP,
        .wpa_group = WPA_CIPHER_CCMP, .eapol_version = 2,
        .wpa_group_update_count = 4, .wpa_pairwise_update_count = 4,
    };
    struct ap *a = os_zalloc(sizeof(*a));
    if (!a) return NULL;
    os_memcpy(a->mac, mac, 6);
    os_memcpy(a->client, client, 6);
    os_memcpy(a->pmk, pmk, 32);
    a->auth = wpa_init(mac, &conf, &callbacks, a);
    if (!a->auth || wpa_init_keys(a->auth)) goto fail;
    size_t n;
    const u8 *rsne = wpa_auth_get_wpa_ie(a->auth, &n);
    if (!rsne || n > *len) goto fail;
    os_memcpy(ie, rsne, n);
    *len = n;
    return a;
fail:
    raven_ap_free(a);
    return NULL;
}

int raven_ap_start(struct ap *a, const u8 *ie, size_t len)
{
    if (a->sta) wpa_auth_sta_deinit(a->sta);
    a->authorized = a->rejected = a->failed = false;
    a->len = 0;
    a->sta = wpa_auth_sta_init(a->auth, a->client, NULL);
    if (!a->sta || wpa_validate_wpa_ie(a->auth, a->sta, 2412, ie, len,
            NULL, 0, NULL, 0, NULL, 0, NULL) != WPA_IE_OK ||
        wpa_auth_sm_event(a->sta, WPA_ASSOC)) return -1;
    return wpa_auth_sta_associated(a->auth, a->sta);
}

int raven_ap_next(struct ap *a, u8 *frame)
{
    if (a->failed || !a->len) return -1;
    size_t n = a->len;
    os_memcpy(frame, a->frame, n);
    a->len = 0;
    return (int)n;
}

int raven_ap_receive(struct ap *a, const u8 *frame, size_t len)
{
    u8 body[1500];
    if (len < 18 || len > 1514 || os_memcmp(frame, a->mac, 6) ||
        os_memcmp(frame + 6, a->client, 6) || WPA_GET_BE16(frame + 12) != 0x888e)
        return -1;
    os_memcpy(body, frame + 14, len - 14);
    wpa_receive(a->auth, a->sta, body, len - 14);
    return a->failed ? -1 : 0;
}

int raven_ap_rekey(struct ap *a) {
    return eloop_register_timeout(0, 0, wpa_rekey_gtk, a->auth, NULL);
}
int raven_ap_rejected(struct ap *a) { return a->rejected && !a->authorized; }
int raven_ap_confirm(struct ap *a, unsigned idx, const u8 *key)
{
    return a->authorized && !a->failed && idx < 4 && a->installed[idx] &&
           os_memcmp_const(a->keys[idx], key, 16) == 0;
}
