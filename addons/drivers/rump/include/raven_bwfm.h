/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Host contract between the selected SDIO transport owner (or rump-host
 * launcher), authenticated post-mount firmware storage, regulatory policy,
 * and the pinned NetBSD bwfm SDIO driver.
 */
#ifndef _RAVEN_BWFM_H_
#define _RAVEN_BWFM_H_

#include <rump_kpi.h>

struct raven_bwfm_firmware {
	const char *code_name;
	const uint8_t *code;
	size_t code_len;
	const char *nvram_name;
	const uint8_t *nvram;
	size_t nvram_len;
	const char *clm_alias;
	const uint8_t *clm;
	size_t clm_len;
};

/* Supply the verified live DTB root compatible string (no default board). */
int raven_bwfm_set_board(const char *compat);
const char *raven_bwfm_board_compatible(void);

/* Register authenticated post-mount firmware buffers for firmload(9). */
int raven_bwfm_set_firmware(const struct raven_bwfm_firmware *fw);
void raven_bwfm_clear_firmware(void);

/* Validate and record an explicit ISO 3166-1 alpha-2 country code.
 * Never inferred from timezone, locale, build host or test site. */
int raven_bwfm_set_country(const char *iso2, int32_t regrev);
bool raven_bwfm_rf_enabled(void);
uint16_t raven_bwfm_channel(unsigned);
bool raven_bwfm_online(void);
void raven_bwfm_poll(void);
bool raven_bwfm_access(const char *, uint32_t, bool);
int raven_bwfm_command(const uint8_t *, size_t);
int raven_bwfm_status(char *, size_t, size_t *);

/* Run deferred NetBSD mountroot hook and link-set 802.11 registration. */
void raven_bwfm_init_80211_funcs(void);
void raven_bwfm_run_mountroot(void);

/* Install regulatory TX/scan gate on the attached bwfm ifnet and attempt to
 * apply any explicitly configured country code to firmware. */
int raven_bwfm_install_reg_gate(void);
int raven_bwfm_activate(void);

/* Entry point when rump-host is built with RAVEN_RUMP_DRIVER=bwfm. */
int rump_bwfm_main(int argc, char **argv);

#endif /* _RAVEN_BWFM_H_ */
