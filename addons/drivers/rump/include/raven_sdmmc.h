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

/* Keep the slot at a stable address for the lifetime of the donor functions.
 * Calls are serialized by the owner; the IRQ and task binding is separate. */
struct raven_sdmmc {
	struct sdmmc_softc slot;
	struct sdmmc_function functions[SD_ARG_CMD52_FUNC_MASK + 1];
	raven_sdio_exec exec;
	void *cookie;
	uint16_t max_block_size;
	int error;
};

int raven_sdmmc_bind(struct raven_sdmmc *, const struct raven_sdio_function *,
    size_t, uint16_t, uint16_t, raven_sdio_exec, void *, device_t);
int raven_sdmmc_attach_args(struct raven_sdmmc *, unsigned int,
    struct sdmmc_attach_args *);
int raven_sdmmc_error(const struct raven_sdmmc *);

#endif
