/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * P4-HOST-SD: the unmodified FreeBSD sdhci_pci driver runs in this process.
 *
 * devd matches QEMU's sdhci-pci function and transfers the BAR, the PCI
 * configuration page, a DMA window and the legacy IRQ.  This program maps
 * those handles, creates the newbus device, lets the FreeBSD driver probe and
 * attach, then issues the SD initialization and block commands through the
 * driver's own mmcbr interface.  Block 0 is read and hashed; block 1 is
 * written, read back and hashed.  No Pi 4 claim is made.
 */

#include <freebsd_kpi.h>

#include <dev/mmc/bridge.h>
#include <dev/mmc/mmcbrvar.h>
#include <dev/mmc/mmcreg.h>
#include <dev/sdhci/sdhci.h>

#include <time.h>
#include <unistd.h>
#include <errno.h>

#include "mmcbr_if.h"

#define RAVEN_NANOSLEEP 0x05
#define RAVEN_MAP 0x40
#define RAVEN_DMA_INFO 0x73
#define RAVEN_IRQ_WAIT 0x75
#define RAVEN_IRQ_ACK 0x76
#define RAVEN_DMA_SYNC 0x77
#define RAVEN_SELF_PROC 0
#define RAVEN_PROT_READ 1
#define RAVEN_PROT_WRITE 2
#define RAVEN_MAP_PACK(prot) ((prot) | (0 << 8))

#define FDH_DMA_HANDLE 5
#define FDH_IRQ_HANDLE 6
#define FDH_BAR_HANDLE 3
#define FDH_CONFIG_HANDLE 4
#define FDH_BLOCK_SIZE 512
#define FDH_IRQ_TIMEOUT_NS 1000000ULL
#define FDH_IRQ_LOOPS 20000

struct raven_dma_info {
	uint64_t bus_addr;
	uint64_t len;
	uint32_t flags;
	uint32_t pad;
};

extern struct kobj_class *const newbus_driver_sdhci_pci;

static long
raven_syscall1(long nr, long a0)
{
	long ret;

	__asm__ __volatile__("syscall"
	    : "=a"(ret)
	    : "a"(nr), "D"(a0)
	    : "rcx", "r11", "memory");
	return (ret);
}

static long
raven_syscall2(long nr, long a0, long a1)
{
	long ret;

	__asm__ __volatile__("syscall"
	    : "=a"(ret)
	    : "a"(nr), "D"(a0), "S"(a1)
	    : "rcx", "r11", "memory");
	return (ret);
}

static long
raven_syscall3(long nr, long a0, long a1, long a2)
{
	long ret;

	__asm__ __volatile__("syscall"
	    : "=a"(ret)
	    : "a"(nr), "D"(a0), "S"(a1), "d"(a2)
	    : "rcx", "r11", "memory");
	return (ret);
}

static long
raven_syscall6(long nr, long a0, long a1, long a2, long a3, long a4, long a5)
{
	register long r10 __asm__("r10") = a3;
	register long r8 __asm__("r8") = a4;
	register long r9 __asm__("r9") = a5;
	long ret;

	__asm__ __volatile__("syscall"
	    : "=a"(ret)
	    : "a"(nr), "D"(a0), "S"(a1), "d"(a2),
	      "r"(r10), "r"(r8), "r"(r9)
	    : "rcx", "r11", "memory");
	return (ret);
}

static long
raven_map(void *handle, unsigned long length, int write)
{
	int prot = RAVEN_PROT_READ | (write ? RAVEN_PROT_WRITE : 0);

	return (raven_syscall6(RAVEN_MAP, RAVEN_SELF_PROC, (long)handle, 0, 0,
	    (long)length, RAVEN_MAP_PACK(prot)));
}

static int
raven_dma_info(int handle, struct raven_dma_info *info)
{
	memset(info, 0, sizeof(*info));
	return ((int)raven_syscall2(RAVEN_DMA_INFO, handle, (long)info));
}

int
fdh_host_dma_sync(int handle, unsigned long offset, unsigned long len,
    unsigned int op)
{
	return ((int)raven_syscall6(RAVEN_DMA_SYNC, handle, (long)offset,
	    (long)len, (long)op, 0, 0));
}

void
fdh_host_sleep_us(unsigned long us)
{
	(void)raven_syscall1(RAVEN_NANOSLEEP, (long)(us * 1000UL));
}

void
fdh_host_write(const char *bytes, unsigned long len)
{
	(void)raven_syscall2(0x03, (long)bytes, (long)len);
}

unsigned long long
fdh_now_us(void)
{
	struct timespec ts;

	if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0)
		return (0);
	return ((unsigned long long)ts.tv_sec * 1000000ULL +
	    (unsigned long long)ts.tv_nsec / 1000ULL);
}

static int
fdh_wait_irq(void)
{
	long count;
	int handle = fdh_shim_irq_handle();

	if (handle < 0)
		return (0);
	count = raven_syscall2(RAVEN_IRQ_WAIT, handle,
	    (long)FDH_IRQ_TIMEOUT_NS);
	if (count <= 0)
		return (0);
	(void)raven_syscall1(RAVEN_IRQ_ACK, handle);
	return (host_irq_dispatch());
}

/* ---------------------------------------------------------------------- */
/* SHA-256                                                                 */
/* ---------------------------------------------------------------------- */

struct fdh_sha256 {
	uint32_t state[8];
	uint64_t bits;
	uint8_t block[64];
	size_t used;
};

static const uint32_t fdh_sha256_k[64] = {
	0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5,
	0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
	0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
	0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
	0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
	0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
	0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
	0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
	0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
	0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
	0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3,
	0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
	0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5,
	0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
	0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
	0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};

static uint32_t
fdh_rotr(uint32_t value, int count)
{
	return ((value >> count) | (value << (32 - count)));
}

static void
fdh_sha256_block(struct fdh_sha256 *ctx, const uint8_t *block)
{
	uint32_t w[64];
	uint32_t a, b, c, d, e, f, g, h;
	uint32_t t1, t2;
	int i;

	for (i = 0; i < 16; i++) {
		w[i] = ((uint32_t)block[i * 4] << 24) |
		    ((uint32_t)block[i * 4 + 1] << 16) |
		    ((uint32_t)block[i * 4 + 2] << 8) |
		    (uint32_t)block[i * 4 + 3];
	}
	for (i = 16; i < 64; i++) {
		uint32_t s0 = fdh_rotr(w[i - 15], 7) ^
		    fdh_rotr(w[i - 15], 18) ^ (w[i - 15] >> 3);
		uint32_t s1 = fdh_rotr(w[i - 2], 17) ^
		    fdh_rotr(w[i - 2], 19) ^ (w[i - 2] >> 10);

		w[i] = w[i - 16] + s0 + w[i - 7] + s1;
	}
	a = ctx->state[0];
	b = ctx->state[1];
	c = ctx->state[2];
	d = ctx->state[3];
	e = ctx->state[4];
	f = ctx->state[5];
	g = ctx->state[6];
	h = ctx->state[7];
	for (i = 0; i < 64; i++) {
		uint32_t s1 = fdh_rotr(e, 6) ^ fdh_rotr(e, 11) ^
		    fdh_rotr(e, 25);
		uint32_t ch = (e & f) ^ (~e & g);
		uint32_t s0 = fdh_rotr(a, 2) ^ fdh_rotr(a, 13) ^
		    fdh_rotr(a, 22);
		uint32_t maj = (a & b) ^ (a & c) ^ (b & c);

		t1 = h + s1 + ch + fdh_sha256_k[i] + w[i];
		t2 = s0 + maj;
		h = g;
		g = f;
		f = e;
		e = d + t1;
		d = c;
		c = b;
		b = a;
		a = t1 + t2;
	}
	ctx->state[0] += a;
	ctx->state[1] += b;
	ctx->state[2] += c;
	ctx->state[3] += d;
	ctx->state[4] += e;
	ctx->state[5] += f;
	ctx->state[6] += g;
	ctx->state[7] += h;
}

static void
fdh_sha256_init(struct fdh_sha256 *ctx)
{
	static const uint32_t initial[8] = {
		0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
		0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
	};

	memcpy(ctx->state, initial, sizeof(initial));
	ctx->bits = 0;
	ctx->used = 0;
}

static void
fdh_sha256_update(struct fdh_sha256 *ctx, const void *data, size_t len)
{
	const uint8_t *bytes = data;

	ctx->bits += (uint64_t)len * 8;
	while (len > 0) {
		size_t take = 64 - ctx->used;

		if (take > len)
			take = len;
		memcpy(ctx->block + ctx->used, bytes, take);
		ctx->used += take;
		bytes += take;
		len -= take;
		if (ctx->used == 64) {
			fdh_sha256_block(ctx, ctx->block);
			ctx->used = 0;
		}
	}
}

static void
fdh_sha256_final(struct fdh_sha256 *ctx, uint8_t digest[32])
{
	uint64_t bits = ctx->bits;
	int i;

	ctx->block[ctx->used++] = 0x80;
	if (ctx->used > 56) {
		while (ctx->used < 64)
			ctx->block[ctx->used++] = 0;
		fdh_sha256_block(ctx, ctx->block);
		ctx->used = 0;
	}
	while (ctx->used < 56)
		ctx->block[ctx->used++] = 0;
	for (i = 0; i < 8; i++)
		ctx->block[56 + i] = (uint8_t)(bits >> (56 - i * 8));
	fdh_sha256_block(ctx, ctx->block);
	for (i = 0; i < 8; i++) {
		digest[i * 4] = (uint8_t)(ctx->state[i] >> 24);
		digest[i * 4 + 1] = (uint8_t)(ctx->state[i] >> 16);
		digest[i * 4 + 2] = (uint8_t)(ctx->state[i] >> 8);
		digest[i * 4 + 3] = (uint8_t)ctx->state[i];
	}
}

static void
fdh_sha256_hex(const void *data, size_t len, char out[65])
{
	struct fdh_sha256 ctx;
	uint8_t digest[32];
	int i;

	fdh_sha256_init(&ctx);
	fdh_sha256_update(&ctx, data, len);
	fdh_sha256_final(&ctx, digest);
	for (i = 0; i < 32; i++)
		snprintf(out + i * 2, 3, "%02x", digest[i]);
	out[64] = '\0';
}

/* ---------------------------------------------------------------------- */
/* MMC requests                                                            */
/* ---------------------------------------------------------------------- */

static void
fdh_request_done(struct mmc_request *req)
{
	req->flags |= MMC_REQ_DONE;
}

static int
fdh_command(device_t sdhci, device_t card, struct sdhci_slot *slot,
    uint32_t opcode, uint32_t arg, uint32_t flags, uint32_t *response,
    void *data_buffer, size_t data_len, int data_flags)
{
	struct mmc_request request;
	struct mmc_command command;
	struct mmc_data data;
	int error, i;

	memset(&request, 0, sizeof(request));
	memset(&command, 0, sizeof(command));
	memset(&data, 0, sizeof(data));
	command.opcode = opcode;
	command.arg = arg;
	command.flags = flags;
	command.mrq = &request;
	if (data_buffer != NULL) {
		data.data = data_buffer;
		data.len = data_len;
		data.flags = (uint32_t)data_flags;
		data.mrq = &request;
		command.data = &data;
	}
	request.cmd = &command;
	request.done = fdh_request_done;
	error = MMCBR_REQUEST(sdhci, card, &request);
	if (error != 0)
		return (error);
	for (i = 0; i < FDH_IRQ_LOOPS; i++) {
		if ((request.flags & MMC_REQ_DONE) != 0)
			break;
		host_pump();
		if (!fdh_wait_irq())
			sdhci_generic_intr(slot);
	}
	if ((request.flags & MMC_REQ_DONE) == 0)
		return (ETIMEDOUT);
	if (response != NULL && (flags & MMC_RSP_PRESENT) != 0)
		*response = command.resp[0];
	return ((int)command.error);
}

static int
fdh_sd_command(device_t sdhci, device_t card, struct sdhci_slot *slot,
    uint32_t opcode, uint32_t arg, uint32_t flags, uint32_t *response)
{
	return (fdh_command(sdhci, card, slot, opcode, arg, flags, response,
	    NULL, 0, 0));
}

static int
fdh_send_app(device_t sdhci, device_t card, struct sdhci_slot *slot,
    uint32_t opcode, uint32_t arg, uint32_t flags, uint32_t *response)
{
	int error;

	error = fdh_sd_command(sdhci, card, slot, MMC_APP_CMD, 0,
	    MMC_RSP_R1 | MMC_CMD_AC, NULL);
	if (error != 0)
		return (error);
	return (fdh_sd_command(sdhci, card, slot, opcode, arg, flags,
	    response));
}

static int
fdh_power_up(device_t sdhci, device_t card)
{
	(void)sdhci;
	mmcbr_set_vdd(card, vdd_330);
	mmcbr_set_bus_mode(card, opendrain);
	mmcbr_set_chip_select(card, cs_dontcare);
	mmcbr_set_bus_width(card, bus_width_1);
	mmcbr_set_power_mode(card, power_up);
	mmcbr_set_clock(card, 0);
	mmcbr_set_timing(card, bus_timing_normal);
	if (mmcbr_update_ios(card) != 0)
		return (1);
	mmcbr_set_vccq(card, vccq_330);
	if (mmcbr_switch_vccq(card) != 0)
		return (1);
	mmcbr_set_clock(card, SD_MMC_CARD_ID_FREQUENCY);
	mmcbr_set_power_mode(card, power_on);
	if (mmcbr_update_ios(card) != 0)
		return (1);
	mmcbr_set_bus_mode(card, pushpull);
	return (mmcbr_update_ios(card));
}

static int
fdh_sd_init(device_t sdhci, device_t card, struct sdhci_slot *slot,
    uint16_t *rca_out, int *high_capacity)
{
	uint32_t response = 0;
	uint32_t ocr_arg;
	int error, i, v2;

	error = fdh_sd_command(sdhci, card, slot, MMC_GO_IDLE_STATE, 0,
	    MMC_RSP_NONE | MMC_CMD_BC, NULL);
	if (error != 0)
		return (error);

	error = fdh_sd_command(sdhci, card, slot, SD_SEND_IF_COND, 0x1aa,
	    MMC_RSP_R7 | MMC_CMD_BCR, &response);
	v2 = (error == 0 && (response & 0xfff) == 0x1aa);
	if (error != 0)
		response = 0;

	ocr_arg = MMC_OCR_320_330 | MMC_OCR_330_340;
	if (v2)
		ocr_arg |= MMC_OCR_CCS;
	error = MMC_ERR_TIMEOUT;
	for (i = 0; i < 1000; i++) {
		error = fdh_send_app(sdhci, card, slot, ACMD_SD_SEND_OP_COND,
		    ocr_arg, MMC_RSP_R3 | MMC_CMD_BCR, &response);
		if (error != 0)
			break;
		if ((response & MMC_OCR_CARD_BUSY) != 0)
			break;
		fdh_delay_us(10000);
	}
	if (error != 0 || (response & MMC_OCR_CARD_BUSY) == 0)
		return (error != 0 ? error : ETIMEDOUT);
	*high_capacity = (response & MMC_OCR_CCS) != 0;

	error = fdh_sd_command(sdhci, card, slot, MMC_ALL_SEND_CID, 0,
	    MMC_RSP_R2 | MMC_CMD_BCR, NULL);
	if (error != 0)
		return (error);
	error = fdh_sd_command(sdhci, card, slot, SD_SEND_RELATIVE_ADDR, 0,
	    MMC_RSP_R6 | MMC_CMD_BCR, &response);
	if (error != 0)
		return (error);
	*rca_out = (uint16_t)(response >> 16);
	error = fdh_sd_command(sdhci, card, slot, MMC_SEND_CSD,
	    (uint32_t)*rca_out << 16, MMC_RSP_R2 | MMC_CMD_BCR, NULL);
	if (error != 0)
		return (error);
	error = fdh_sd_command(sdhci, card, slot, MMC_SELECT_CARD,
	    (uint32_t)*rca_out << 16, MMC_RSP_R1B | MMC_CMD_AC, &response);
	if (error != 0)
		return (error);
	error = fdh_sd_command(sdhci, card, slot, MMC_SET_BLOCKLEN,
	    FDH_BLOCK_SIZE, MMC_RSP_R1 | MMC_CMD_AC, &response);
	return (error);
}

static int
fdh_wait_ready(device_t sdhci, device_t card, struct sdhci_slot *slot,
    uint16_t rca)
{
	uint32_t status = 0;
	int error, i;

	for (i = 0; i < 100; i++) {
		error = fdh_sd_command(sdhci, card, slot, MMC_SEND_STATUS,
		    (uint32_t)rca << 16, MMC_RSP_R1 | MMC_CMD_AC, &status);
		if (error != 0)
			return (error);
		if ((status & R1_READY_FOR_DATA) != 0 &&
		    R1_CURRENT_STATE(status) == R1_STATE_TRAN)
			return (0);
		fdh_delay_us(1000);
	}
	return (ETIMEDOUT);
}

static uint32_t
fdh_block_arg(int high_capacity, uint32_t block)
{
	return (high_capacity ? block : block * FDH_BLOCK_SIZE);
}

/* ---------------------------------------------------------------------- */
/* Main                                                                    */
/* ---------------------------------------------------------------------- */

static const char *
fdh_argument(int argc, char **argv, const char *prefix)
{
	int i;

	for (i = 1; i < argc; i++) {
		if (strncmp(argv[i], prefix, strlen(prefix)) == 0)
			return (argv[i] + strlen(prefix));
	}
	return (NULL);
}

int
main(int argc, char **argv)
{
	const char *bar_text = fdh_argument(argc, argv, "bar_size=");
	const char *dma_text = fdh_argument(argc, argv, "dma=");
	const char *irq_text = fdh_argument(argc, argv, "irq=");
	const char *device = fdh_argument(argc, argv, "device=");
	unsigned long bar_size = bar_text != NULL ?
	    strtoul(bar_text, NULL, 10) : 256;
	unsigned long bar_map_size = bar_size < 4096 ? 4096 : bar_size;
	unsigned long dma_size = dma_text != NULL ?
	    strtoul(dma_text, NULL, 10) : 0;
	int irq_line = irq_text != NULL ? (int)strtol(irq_text, NULL, 10) : 0;
	struct raven_dma_info dma_info;
	device_t pci, sdhci, card;
	struct sdhci_slot *slot;
	long bar, config, dma;
	uint16_t rca = 0;
	int high_capacity = 0;
	uint8_t block0[FDH_BLOCK_SIZE];
	uint8_t block1[FDH_BLOCK_SIZE];
	uint8_t readback[FDH_BLOCK_SIZE];
	char hash[65];
	int error, i;

	(void)dma_size;
	if (device == NULL)
		device = "00:04.0";
	printf("freebsd-host-sd: device=%s bar_size=%lu irq=%d\n", device,
	    bar_size, irq_line);

	bar = raven_map((void *)FDH_BAR_HANDLE, bar_map_size, 1);
	if (bar < 0) {
		printf("freebsd-host-sd: BAR map failed\n");
		return (1);
	}
	config = raven_map((void *)FDH_CONFIG_HANDLE, 4096, 1);
	if (config < 0) {
		printf("freebsd-host-sd: config map failed\n");
		return (1);
	}
	if (raven_dma_info(FDH_DMA_HANDLE, &dma_info) != 0) {
		printf("freebsd-host-sd: dma info failed\n");
		return (1);
	}
	dma = raven_map((void *)FDH_DMA_HANDLE, (unsigned long)dma_info.len, 1);
	if (dma < 0) {
		printf("freebsd-host-sd: dma map failed\n");
		return (1);
	}
	printf("freebsd-host-sd: bar=0x%lx config=0x%lx dma=0x%lx len=%llu irq_handle=%d\n",
	    bar, config, dma, (unsigned long long)dma_info.len, FDH_IRQ_HANDLE);
	fdh_shim_configure((uintptr_t)bar, bar_map_size, (uintptr_t)config, 4096,
	    (uintptr_t)dma, dma_info.bus_addr, dma_info.len, FDH_DMA_HANDLE,
	    FDH_IRQ_HANDLE, irq_line);

	newbus_register_driver(newbus_driver_sdhci_pci);
	pci = device_add_child(NULL, "pci", 0);
	if (pci == NULL) {
		printf("freebsd-host-sd: pci device allocation failed\n");
		return (1);
	}
	sdhci = device_add_child(pci, "sdhci_pci", 0);
	if (sdhci == NULL) {
		printf("freebsd-host-sd: sdhci device allocation failed\n");
		return (1);
	}
	error = device_probe_and_attach(sdhci);
	if (error != 0) {
		printf("freebsd-host-sd: probe/attach failed %d\n", error);
		return (1);
	}
	printf("freebsd-host-sd: probe ok desc=%s\n",
	    device_get_desc(sdhci) != NULL ? device_get_desc(sdhci) : "none");

	card = device_find_child(sdhci, "mmc", DEVICE_UNIT_ANY);
	if (card == NULL) {
		printf("freebsd-host-sd: no mmc card device\n");
		return (1);
	}
	slot = device_get_ivars(card);
	if (slot == NULL) {
		printf("freebsd-host-sd: slot ivars missing\n");
		return (1);
	}

	error = fdh_power_up(sdhci, card);
	if (error != 0) {
		printf("freebsd-host-sd: power up failed %d\n", error);
		return (1);
	}
	if (MMCBR_ACQUIRE_HOST(sdhci, card) != 0) {
		printf("freebsd-host-sd: acquire host failed\n");
		return (1);
	}
	error = fdh_sd_init(sdhci, card, slot, &rca, &high_capacity);
	if (error != MMC_ERR_NONE) {
		printf("freebsd-host-sd: sd init failed %d\n", error);
		(void)MMCBR_RELEASE_HOST(sdhci, card);
		return (1);
	}
	printf("freebsd-host-sd: card rca=0x%04x high_capacity=%d\n", rca,
	    high_capacity);

	for (i = 0; i < FDH_BLOCK_SIZE; i++)
		block0[i] = (uint8_t)(i * 7 + 3);
	error = fdh_command(sdhci, card, slot, MMC_READ_SINGLE_BLOCK,
	    fdh_block_arg(high_capacity, 0),
	    MMC_RSP_R1 | MMC_CMD_ADTC, NULL, block0, FDH_BLOCK_SIZE,
	    MMC_DATA_READ);
	if (error != MMC_ERR_NONE) {
		printf("freebsd-host-sd: block 0 read failed %d\n", error);
		(void)MMCBR_RELEASE_HOST(sdhci, card);
		return (1);
	}
	fdh_sha256_hex(block0, sizeof(block0), hash);
	printf("freebsd-host-sd: block0 sha256=%s\n", hash);

	for (i = 0; i < FDH_BLOCK_SIZE; i++)
		block1[i] = (uint8_t)(i * 13 + 9);
	fdh_sha256_hex(block1, sizeof(block1), hash);
	printf("freebsd-host-sd: block1 write sha256=%s\n", hash);
	error = fdh_command(sdhci, card, slot, MMC_WRITE_BLOCK,
	    fdh_block_arg(high_capacity, 1),
	    MMC_RSP_R1 | MMC_CMD_ADTC, NULL, block1, FDH_BLOCK_SIZE,
	    MMC_DATA_WRITE);
	if (error != MMC_ERR_NONE) {
		printf("freebsd-host-sd: block 1 write failed %d\n", error);
		(void)MMCBR_RELEASE_HOST(sdhci, card);
		return (1);
	}
	error = fdh_wait_ready(sdhci, card, slot, rca);
	if (error != 0) {
		printf("freebsd-host-sd: block 1 ready wait failed %d\n", error);
		(void)MMCBR_RELEASE_HOST(sdhci, card);
		return (1);
	}
	memset(readback, 0, sizeof(readback));
	error = fdh_command(sdhci, card, slot, MMC_READ_SINGLE_BLOCK,
	    fdh_block_arg(high_capacity, 1),
	    MMC_RSP_R1 | MMC_CMD_ADTC, NULL, readback, FDH_BLOCK_SIZE,
	    MMC_DATA_READ);
	if (error != MMC_ERR_NONE) {
		printf("freebsd-host-sd: block 1 read failed %d\n", error);
		(void)MMCBR_RELEASE_HOST(sdhci, card);
		return (1);
	}
	fdh_sha256_hex(readback, sizeof(readback), hash);
	printf("freebsd-host-sd: block1 read sha256=%s\n", hash);
	if (memcmp(block1, readback, sizeof(block1)) != 0) {
		printf("freebsd-host-sd: block1 readback mismatch\n");
		(void)MMCBR_RELEASE_HOST(sdhci, card);
		return (1);
	}
	(void)MMCBR_RELEASE_HOST(sdhci, card);
	printf("freebsd-host-sd: pass\n");
	(void)device_detach(sdhci);
	return (0);
}
