/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */

/* Exercise the private callbacks exactly as installed by the driver. */
#include "../../addons/drivers/rump/src/bwfm_glue.c"

int
bwfm_test_irq(struct raven_sdmmc *host, int handle)
{
	active_irq_handle = handle;
	return sdio_irq_pump(host);
}

#ifdef BWFM_HOST_TEST
int
bwfm_test_activate(const uint8_t *input, size_t len, struct raven_sdmmc *host)
{
	struct raven_sdmmc *previous = active_sdmmc;
	active_sdmmc = host;
	int error = activate_country(input, len);
	active_sdmmc = previous;
	return error;
}

void
bwfm_test_start(struct raven_sdmmc *host)
{
	struct raven_sdmmc *previous = active_sdmmc;
	active_sdmmc = host;
	rump_host_ifnet->if_start(rump_host_ifnet);
	active_sdmmc = previous;
}

int
bwfm_test_paths(uint32_t chip, uint8_t rev, const char *board,
    char *inventory, char *clm, char *alias)
{
	struct raven_wifi_names names;
	int err = raven_sdio_owner_wifi_names(chip, rev, board, &names);
	if (err != 0)
		return err;
	char code[96], nvram[96], blob[96];
	err = firmware_names(&names, code, nvram, blob, alias);
	if (!err)
		err = firmware_path(&names, NULL, inventory, 160);
	if (!err)
		err = firmware_path(&names, blob, clm, 160);
	return err;
}

int
bwfm_test_control(struct raven_sdmmc *host, int handle, kcondvar_t *cv,
    kmutex_t *mtx)
{
	active_irq_handle = handle;
	active_sdmmc = host;
	int error = raven_bwfm_cv_timedwait(cv, mtx, 5000);
	active_sdmmc = NULL;
	return error;
}
#endif
