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
