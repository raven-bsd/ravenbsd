/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <sys/param.h>
#include <sys/systm.h>
#include <sys/malloc.h>

#include "raven_sdmmc.h"

/* Host workqueue ABI (host_services.c). Keep this translation unit on the
 * donor header layout so sdmmc.c and sdmmc_io.c share one softc layout. */
struct raven_host_work {
	void (*func)(void *);
	void *arg;
	int pending;
	struct raven_host_work *next;
};
extern int workqueue_create(void **, const char *, void (*)(void *, void *),
    void *, int, int, int);
extern int workqueue_enqueue(void *, struct raven_host_work *, void *);
extern void workqueue_wait(void *, struct raven_host_work *);
extern void workqueue_destroy(void *);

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

static void
raven_sdmmc_card_enable_intr(sdmmc_chipset_handle_t handle, int enable)
{
	struct raven_sdmmc *host = handle;

	host->irq_enabled = enable != 0;
	if (!host->irq_enabled)
		host->irq_ack_pending = false;
	if (host->enable_irq != NULL) {
		int error = host->enable_irq(host->irq_cookie, enable);
		if (error != 0)
			host->error = error;
	}
}

static void
raven_sdmmc_card_intr_ack(sdmmc_chipset_handle_t handle)
{
	struct raven_sdmmc *host = handle;

	/* NetBSD calls this after its interrupt callback. bwfm's callback
	 * only queues the card service task, so defer the hardware ACK. */
	host->irq_ack_pending = host->irq_enabled;
}

static struct sdmmc_chip_functions raven_sdmmc_chip = {
	.host_maxblklen = raven_sdmmc_max_block,
	.exec_command = raven_sdmmc_exec,
	.card_enable_intr = raven_sdmmc_card_enable_intr,
	.card_intr_ack = raven_sdmmc_card_intr_ack,
};

/* Run the deferred NetBSD SDMMC task on the host workqueue, never inside
 * the hard interrupt handler. The donor task queue coalesces pending work. */
static void
raven_sdmmc_irq_work(struct raven_host_work *work, void *context)
{
	struct raven_sdmmc *host = context;
	struct sdmmc_softc *sc = &host->slot;
	struct sdmmc_task *task;
	bool enabled;

	(void)work;
	for (;;) {
		mutex_enter(&sc->sc_tskq_mtx);
		task = TAILQ_FIRST(&sc->sc_tskq);
		if (task == NULL) {
			mutex_exit(&sc->sc_tskq_mtx);
			break;
		}
		TAILQ_REMOVE(&sc->sc_tskq, task, next);
		task->sc = NULL;
		task->onqueue = 0;
		sc->sc_curtask = task;
		enabled = host->irq_enabled;
		mutex_exit(&sc->sc_tskq_mtx);
		if (enabled)
			(*task->func)(task->arg);
		mutex_enter(&sc->sc_tskq_mtx);
		sc->sc_curtask = NULL;
		cv_broadcast(&sc->sc_tskq_cv);
		mutex_exit(&sc->sc_tskq_mtx);
	}
	if (host->irq_ack_pending) {
		host->irq_ack_pending = false;
		if (host->error == 0 && host->ack_irq != NULL)
			host->error = host->ack_irq(host->irq_cookie);
	}
}

struct raven_sdmmc *
raven_sdmmc_new(void)
{
	return kern_malloc(sizeof(struct raven_sdmmc), M_WAITOK | M_ZERO);
}

void
raven_sdmmc_free(struct raven_sdmmc *host)
{
	if (host == NULL)
		return;
	raven_sdmmc_unbind(host);
	kern_free(host);
}

int
raven_sdmmc_bind(struct raven_sdmmc *host,
    const struct raven_sdio_function *inventory, size_t count, uint16_t rca,
    uint16_t max_block_size, raven_sdio_exec exec, void *cookie,
    raven_sdio_intr_enable enable_irq, raven_sdio_intr_ack ack_irq,
    void *irq_cookie, device_t dev)
{
	if (host == NULL || host->bound || inventory == NULL || count == 0 ||
	    count > __arraycount(host->functions) || rca == 0 ||
	    max_block_size == 0 || exec == NULL)
		return EINVAL;

	memset(host, 0, sizeof(*host));
	host->exec = exec;
	host->cookie = cookie;
	host->enable_irq = enable_irq;
	host->ack_irq = ack_irq;
	host->irq_cookie = irq_cookie;
	host->max_block_size = max_block_size;
	host->slot.sc_dev = dev != NULL ? dev : (device_t)&host->slot;
	host->slot.sc_sct = &raven_sdmmc_chip;
	host->slot.sc_sch = host;
	host->slot.sc_flags = SMF_SD_MODE | SMF_IO_MODE | SMF_CARD_PRESENT;
	host->slot.sc_function_count = count - 1;
	host->slot.sc_fn0 = &host->functions[0];
	host->slot.sc_card = host->slot.sc_fn0;
	SIMPLEQ_INIT(&host->slot.sf_head);
	TAILQ_INIT(&host->slot.sc_tskq);
	TAILQ_INIT(&host->slot.sc_intrq);
	sdmmc_init_task(&host->slot.sc_intr_task, sdmmc_intr_task,
	    &host->slot);
	mutex_init(&host->slot.sc_mtx, MUTEX_DEFAULT, 0);
	mutex_init(&host->slot.sc_tskq_mtx, MUTEX_DEFAULT, 0);
	cv_init(&host->slot.sc_tskq_cv, "sdmmc");
	host->irq_work = kern_malloc(sizeof(struct raven_host_work),
	    M_WAITOK | M_ZERO);
	if (host->irq_work == NULL)
		return ENOMEM;
	if (workqueue_create(&host->irq_wq, "sdmmc-irq",
	    (void (*)(void *, void *))raven_sdmmc_irq_work, host, 0, 0, 0) != 0) {
		kern_free(host->irq_work);
		host->irq_work = NULL;
		cv_destroy(&host->slot.sc_tskq_cv);
		mutex_destroy(&host->slot.sc_tskq_mtx);
		mutex_destroy(&host->slot.sc_mtx);
		return ENOMEM;
	}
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
	host->bound = true;
	return 0;
}

int
raven_sdmmc_attach_args(struct raven_sdmmc *host, unsigned int number,
    struct sdmmc_attach_args *args)
{
	if (host == NULL || !host->bound)
		return EINVAL;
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
	return host == NULL ? EINVAL : host->error;
}

void *
raven_sdmmc_intr_establish(struct raven_sdmmc *host,
    int (*fun)(void *), void *arg, const char *name)
{
	if (host == NULL || !host->bound || host->error != 0)
		return NULL;
	return sdmmc_intr_establish(host->slot.sc_dev, fun, arg, name);
}

void
raven_sdmmc_intr_disestablish(struct raven_sdmmc *host, void *cookie)
{
	if (host == NULL || !host->bound || cookie == NULL)
		return;
	sdmmc_intr_disestablish(cookie);
}

int
raven_sdmmc_irq(struct raven_sdmmc *host)
{
	if (host == NULL || !host->bound)
		return EINVAL;
	if (host->error != 0)
		return host->error;
	if (!host->irq_enabled)
		return 0;
	if (host->slot.sc_dev == NULL)
		return EINVAL;
	sdmmc_card_intr(host->slot.sc_dev);
	return workqueue_enqueue(host->irq_wq,
	    (struct raven_host_work *)host->irq_work, NULL);
}

int
raven_sdmmc_work_run(struct raven_sdmmc *host)
{
	bool pending;

	if (host == NULL || !host->bound)
		return EINVAL;
	mutex_enter(&host->slot.sc_tskq_mtx);
	pending = !TAILQ_EMPTY(&host->slot.sc_tskq);
	mutex_exit(&host->slot.sc_tskq_mtx);
	if (pending && host->irq_enabled)
		(void)workqueue_enqueue(host->irq_wq,
		    (struct raven_host_work *)host->irq_work, NULL);
	workqueue_wait(host->irq_wq, (struct raven_host_work *)host->irq_work);
	return host->error;
}

void
raven_sdmmc_unbind(struct raven_sdmmc *host)
{
	if (host == NULL || !host->bound)
		return;
	workqueue_destroy(host->irq_wq);
	host->irq_wq = NULL;
	if (host->irq_work != NULL) {
		kern_free(host->irq_work);
		host->irq_work = NULL;
	}
	cv_destroy(&host->slot.sc_tskq_cv);
	mutex_destroy(&host->slot.sc_tskq_mtx);
	mutex_destroy(&host->slot.sc_mtx);
	host->bound = false;
}
