/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */

/* Access the donor's static match and I/O functions without changing them.
 * The link retains those paths and omits the uncalled network attachment.
 * The donor's kernel printf returns void; keep it distinct from libc. */
#define printf raven_bwfm_binding_printf
#include "if_bwfm_sdio.c"
#undef printf
#include "raven_sdmmc.h"

extern void raven_bwfm_binding_log(const char *, size_t);

static void
log_message(const char *format, va_list ap)
{
	char message[256];
	int length = vsnprintf(message, sizeof(message), format, ap);

	if (length > 0)
		raven_bwfm_binding_log(message, MIN((size_t)length, sizeof(message) - 1));
}

void
raven_bwfm_binding_printf(const char *format, ...)
{
	va_list ap;

	va_start(ap, format);
	log_message(format, ap);
	va_end(ap);
}

void
device_printf(device_t dev, const char *format, ...)
{
	va_list ap;

	(void)dev;
	va_start(ap, format);
	log_message(format, ap);
	va_end(ap);
}

/* The slot has no DMA grant. A donor attempt to use DMA is a test
 * failure, including when its ordinary fallback to PIO would succeed. */
int
bus_dmamap_load(bus_dma_tag_t tag __unused, bus_dmamap_t map __unused,
    void *data __unused, bus_size_t size __unused, struct proc *proc __unused,
    int flags __unused)
{
	__builtin_trap();
}

void
bus_dmamap_sync(bus_dma_tag_t tag __unused, bus_dmamap_t map __unused,
    bus_addr_t offset __unused, bus_size_t size __unused, int flags __unused)
{
	__builtin_trap();
}

void
bus_dmamap_unload(bus_dma_tag_t tag __unused, bus_dmamap_t map __unused)
{
	__builtin_trap();
}

/* Guest-side allocator shim for the host workqueue and donor Interrupt
 * handler. It has no rumpuser runtime; production supplies these in kpi.c. */
static unsigned char fixture_heap[256 * 1024] __aligned(16);
static size_t fixture_heap_used;

void *
kmem_alloc(size_t size, km_flag_t flags)
{
	size = (size + 15) & ~(size_t)15;
	if (size > sizeof(fixture_heap) - fixture_heap_used)
		return NULL;
	void *p = &fixture_heap[fixture_heap_used];
	fixture_heap_used += size;
	if (((int)flags & 2) != 0)
		memset(p, 0, size);
	return p;
}

void *
kmem_zalloc(size_t size, km_flag_t flags)
{
	return kmem_alloc(size, (km_flag_t)((int)flags | 2));
}

void
kmem_free(void *p, size_t size)
{
	(void)p;
	(void)size;
}

void *
kern_malloc(unsigned long size, int flags)
{
	return kmem_zalloc(size, (km_flag_t)flags);
}

void *
kern_realloc(void *p, unsigned long size, int flags)
{
	(void)p;
	(void)size;
	(void)flags;
	return NULL;
}

void
kern_free(void *p)
{
	(void)p;
}

/* Single-threaded guest locks: the donor task queue serializes itself, while
 * the host service loop runs deferred work between command calls. */
void mutex_init(kmutex_t *m, kmutex_type_t type, int ipl) { (void)m; (void)type; (void)ipl; }
void mutex_destroy(kmutex_t *m) { (void)m; }
void mutex_enter(kmutex_t *m) { (void)m; }
void mutex_exit(kmutex_t *m) { (void)m; }
int mutex_owned(const kmutex_t *m) { (void)m; return 1; }
int mutex_tryenter(kmutex_t *m) { (void)m; return 1; }
void cv_init(kcondvar_t *c, const char *n) { (void)c; (void)n; }
void cv_destroy(kcondvar_t *c) { (void)c; }
void cv_wait(kcondvar_t *c, kmutex_t *m) { (void)c; (void)m; }
int cv_timedwait(kcondvar_t *c, kmutex_t *m, int t) { (void)c; (void)m; (void)t; return 0; }
void cv_signal(kcondvar_t *c) { (void)c; }
void cv_broadcast(kcondvar_t *c) { (void)c; }

/* Guest fixture: the slot installs its own stable address as the device. */
void *
device_private(device_t dev)
{
	return dev;
}

static struct sdmmc_task irq_followup;
static bool irq_serviced;

static void
service_card(void *cookie __unused)
{
	irq_serviced = true;
}

void
raven_bwfm_binding_queue_irq_work(struct raven_sdmmc *host)
{
	irq_serviced = false;
	sdmmc_init_task(&irq_followup, service_card, NULL);
	sdmmc_add_task(&host->slot, &irq_followup);
}

bool
raven_bwfm_binding_irq_serviced(void)
{
	return irq_serviced;
}

#define CHECK(condition) do { if (!(condition)) return __LINE__; } while (0)

int
raven_bwfm_binding_check(const struct raven_sdio_function *functions, size_t count,
    uint16_t rca, uint16_t max_block_size, raven_sdio_exec exec, void *cookie,
    bool expect_match, int expected_error)
{
	struct raven_sdmmc host = {0};
	struct bwfm_sdio_softc bwfm = {0};
	struct sdmmc_function *pointers[__arraycount(host.functions)];
	struct sdmmc_function *fn;
	unsigned int matches = 0;

	CHECK(raven_sdmmc_bind(&host, functions, count, rca, max_block_size,
	    exec, cookie, NULL, NULL, NULL, NULL) == 0);
	SIMPLEQ_FOREACH(fn, &host.slot.sf_head, sf_list) {
		pointers[fn->number] = fn;
		if (fn->number != 0) {
			struct sdmmc_attach_args args;
			CHECK(raven_sdmmc_attach_args(&host, fn->number, &args) == 0);
			CHECK(args.sf == fn && args.interface == functions[fn->number].interface);
			if (bwfm_sdio_match(NULL, NULL, &args)) {
				CHECK(fn->number == 1);
				matches++;
			}
		}
	}
	CHECK(matches == (expect_match ? 1U : 0U));
	if (!expect_match)
		return 0;

	bwfm.sc_sf = pointers;
	uint8_t scalar = bwfm_sdio_read_1(&bwfm, BWFM_SDIO_FUNC1_CHIPCLKCSR);
	if (expected_error == ETIMEDOUT) {
		CHECK(scalar == 0); /* NetBSD scalar wrappers cannot return errno. */
		CHECK(raven_sdmmc_error(&host) == ETIMEDOUT);
		struct sdmmc_attach_args args;
		CHECK(raven_sdmmc_attach_args(&host, 1, &args) == ETIMEDOUT);
	} else {
		CHECK(scalar == BWFM_SDIO_FUNC1_CHIPCLKCSR_ALP_AVAIL);
		CHECK(raven_sdmmc_error(&host) == 0);
	}

	char data[4] __aligned(4) = {0x55, 0x55, 0x55, 0x55};
	CHECK(bwfm_sdio_buf_read(&bwfm, pointers[1], 0x200, data,
	    sizeof(data)) == expected_error);
	CHECK(raven_sdmmc_error(&host) == expected_error);
	for (size_t byte = 0; byte < sizeof(data); byte++)
		CHECK(data[byte] == (expected_error == 0 ? 0x5a : 0x55));

	if (expected_error != 0) {
		struct sdmmc_command command = {
			.c_opcode = SD_IO_RW_DIRECT,
			.c_flags = SCF_CMD_AC | SCF_RSP_R5,
		};
		CHECK(sdmmc_mmc_command(&host.slot, &command) == expected_error);
		CHECK(command.c_error == expected_error && command.c_resp[0] == 0);
		CHECK((command.c_flags & SCF_ITSDONE) != 0);
	}
	return 0;
}
