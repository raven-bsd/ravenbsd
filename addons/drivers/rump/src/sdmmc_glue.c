/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <sys/param.h>
#include <sys/systm.h>

#include "raven_sdmmc.h"

static int
raven_sdmmc_max_block(sdmmc_chipset_handle_t handle)
{
	struct raven_sdmmc *host = handle;

	return host->max_block_size;
}

static int
raven_sdmmc_issue(struct raven_sdmmc *host, struct sdmmc_command *cmd)
{
	if (host->error != 0)
		return host->error;
	if (cmd->c_opcode != SD_IO_RW_DIRECT &&
	    cmd->c_opcode != SD_IO_RW_EXTENDED)
		return EOPNOTSUPP;
	if ((cmd->c_flags & SCF_RSP_MASK) != SCF_RSP_R5 ||
	    cmd->c_dmamap != NULL)
		return EINVAL;
	if (cmd->c_opcode == SD_IO_RW_DIRECT) {
		if ((cmd->c_flags & SCF_CMD_MASK) != SCF_CMD_AC ||
		    cmd->c_datalen != 0 || cmd->c_blklen != 0 || cmd->c_data != NULL)
			return EINVAL;
	} else {
		bool read = (cmd->c_arg & SD_ARG_CMD53_WRITE) == 0;
		if ((cmd->c_flags & SCF_CMD_MASK) != SCF_CMD_ADTC ||
		    read != ((cmd->c_flags & SCF_CMD_READ) != 0) ||
		    cmd->c_data == NULL || cmd->c_datalen <= 0 ||
		    cmd->c_blklen <= 0 || cmd->c_blklen > host->max_block_size)
			return EINVAL;
	}

	return host->exec(host->cookie, cmd->c_opcode, cmd->c_arg, cmd->c_blklen,
	    cmd->c_data, cmd->c_datalen, &cmd->c_resp[0]);
}

static void
raven_sdmmc_exec(sdmmc_chipset_handle_t handle, struct sdmmc_command *cmd)
{
	struct raven_sdmmc *host = handle;

	memset(cmd->c_resp, 0, sizeof(cmd->c_resp));
	cmd->c_buf = cmd->c_data;
	cmd->c_resid = cmd->c_datalen;
	cmd->c_error = raven_sdmmc_issue(host, cmd);
	if (cmd->c_error == 0) {
		cmd->c_resid = 0;
		if (cmd->c_datalen != 0)
			cmd->c_buf += cmd->c_datalen;
	} else {
		/* Scalar sdmmc_io_read_1/write_1 discard c_error. Latch it at
		 * the chipset so an attach attempt cannot continue on bad data. */
		host->error = cmd->c_error;
	}
	cmd->c_flags |= SCF_ITSDONE;
}

static struct sdmmc_chip_functions raven_sdmmc_chip = {
	.host_maxblklen = raven_sdmmc_max_block,
	.exec_command = raven_sdmmc_exec,
};

int
raven_sdmmc_bind(struct raven_sdmmc *host,
    const struct raven_sdio_function *inventory, size_t count, uint16_t rca,
    uint16_t max_block_size, raven_sdio_exec exec, void *cookie, device_t dev)
{
	if (inventory == NULL || count == 0 ||
	    count > __arraycount(host->functions) || rca == 0 ||
	    max_block_size == 0 || exec == NULL)
		return EINVAL;

	memset(host, 0, sizeof(*host));
	host->exec = exec;
	host->cookie = cookie;
	host->max_block_size = max_block_size;
	host->slot.sc_dev = dev;
	host->slot.sc_sct = &raven_sdmmc_chip;
	host->slot.sc_sch = host;
	host->slot.sc_flags = SMF_SD_MODE | SMF_IO_MODE | SMF_CARD_PRESENT;
	host->slot.sc_function_count = count - 1;
	host->slot.sc_fn0 = &host->functions[0];
	host->slot.sc_card = host->slot.sc_fn0;
	SIMPLEQ_INIT(&host->slot.sf_head);
	for (size_t n = 0; n < count; n++) {
		struct sdmmc_function *fn = &host->functions[n];

		fn->sc = &host->slot;
		fn->rca = rca;
		fn->number = n;
		fn->interface = inventory[n].interface;
		fn->blklen = max_block_size;
		fn->cis.manufacturer = inventory[n].manufacturer;
		fn->cis.product = inventory[n].product;
		SIMPLEQ_INSERT_TAIL(&host->slot.sf_head, fn, sf_list);
	}
	return 0;
}

int
raven_sdmmc_attach_args(struct raven_sdmmc *host, unsigned int number,
    struct sdmmc_attach_args *args)
{
	if (host->error != 0)
		return host->error;
	if (number == 0 || number > (unsigned int)host->slot.sc_function_count)
		return EINVAL;

	struct sdmmc_function *fn = &host->functions[number];
	*args = (struct sdmmc_attach_args) {
		.manufacturer = fn->cis.manufacturer,
		.product = fn->cis.product,
		.interface = fn->interface,
		.sf = fn,
	};
	return 0;
}

int
raven_sdmmc_error(const struct raven_sdmmc *host)
{
	return host->error;
}
