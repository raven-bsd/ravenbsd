/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RAVEN_SDMMC_H
#define RAVEN_SDMMC_H

#include <dev/sdmmc/sdmmc_ioreg.h>
#include <dev/sdmmc/sdmmcvar.h>

/* Ordered by function number, including the common function at index zero.
 * A missing MANFID is represented by the donor's zero-initialized IDs. */
struct raven_sdio_function {
	uint16_t manufacturer;
	uint16_t product;
	uint8_t interface;
};

/* Execute one PIO command on the selected owner. Return a positive errno on
 * failure; only success defines the response and validates the data buffer. */
typedef int (*raven_sdio_exec)(void *, uint16_t, uint32_t, uint16_t,
    uint8_t *, size_t, uint32_t *);

/* The owner's SDHCI card-interrupt enable/disable and post-handler ACK.
 * An error is latched at the SDMMC owner; no further commands are issued. */
typedef int (*raven_sdio_intr_enable)(void *, int);
typedef int (*raven_sdio_intr_ack)(void *);

struct workqueue;
struct work;
struct device;

/* Keep the slot at a stable address for the lifetime of the donor functions.
 * Calls are serialized by the owner; the IRQ and task binding is separate. */
struct raven_sdmmc {
	struct sdmmc_softc slot;
	struct sdmmc_function functions[SD_ARG_CMD52_FUNC_MASK + 1];
	void *irq_wq;
	void *irq_work;
	raven_sdio_exec exec;
	void *cookie;
	raven_sdio_intr_enable enable_irq;
	raven_sdio_intr_ack ack_irq;
	void *irq_cookie;
	uint16_t max_block_size;
	int error;
	bool bound;
	bool irq_enabled;
	bool irq_ack_pending;
};

struct raven_sdmmc *raven_sdmmc_new(void);
void raven_sdmmc_free(struct raven_sdmmc *);
int raven_sdmmc_bind(struct raven_sdmmc *, const struct raven_sdio_function *,
    size_t, uint16_t, uint16_t, raven_sdio_exec, void *,
    raven_sdio_intr_enable, raven_sdio_intr_ack, void *, device_t);
int raven_sdmmc_attach_args(struct raven_sdmmc *, unsigned int,
    struct sdmmc_attach_args *);
int raven_sdmmc_error(const struct raven_sdmmc *);
void *raven_sdmmc_intr_establish(struct raven_sdmmc *,
    int (*)(void *), void *, const char *);
void raven_sdmmc_intr_disestablish(struct raven_sdmmc *, void *);
int raven_sdmmc_irq(struct raven_sdmmc *);
int raven_sdmmc_work_run(struct raven_sdmmc *);
void raven_sdmmc_unbind(struct raven_sdmmc *);

#endif
