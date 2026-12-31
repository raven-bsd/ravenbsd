/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * NetBSD-facing end of the host. Keep the donor's cfattach, audio_hw_if
 * and mixer types in this translation unit, separate from the PCI host ABI.
 */
#include <sys/param.h>
#include <sys/systm.h>
#include <sys/device.h>
#include <sys/bus.h>
#include <sys/kmem.h>
#include <sys/proc.h>
#include <sys/audioio.h>
#include <dev/audio/audio_if.h>
#include <interface/vchiq_arm/vchiq_core.h>
#include <interface/vchiq_arm/vchiq_netbsd.h>

extern struct cfattach vcaudio_ca;
extern int vchiq_init(void);
extern void vchiq_core_initialize(void);

/* Call through the donor declaration, just as vcaudio_attach does. */
int
raven_device_private_test(void *dev, void *expected)
{
	return device_private(dev) == expected ? 0 : EIO;
}

/* INIT only wakes platd. Do not return to the donor's connected callbacks
 * until the remote master has actually initialised its half of slot zero. */
int
raven_vchiq_wait_master(void *slots, unsigned retries, void (*pause_ms)(void))
{
	VCHIQ_SLOT_ZERO_T *z = slots;
	for (unsigned n = 0; ; ++n) {
		if (le32toh(__atomic_load_n(&z->master.initialised,
		    __ATOMIC_ACQUIRE)) == 1) {
			__asm__ volatile("dmb sy" ::: "memory");
			return 0;
		}
		if (n == retries)
			return ETIMEDOUT;
		pause_ms();
	}
}

static VCHIQ_SLOT_ZERO_T *test_slots;
static unsigned test_waits;

static void
fake_wait(void)
{
	if (++test_waits == 25)
		test_slots->master.initialised = htole32(1);
}

/* Exercise donor code without publishing a bus address or accessing MMIO. */
int
raven_vchiq_slots_test(void)
{
	const size_t size = (VCHIQ_SLOT_ZERO_SLOTS + 64) * VCHIQ_SLOT_SIZE;
	void *area = kmem_zalloc(size + VCHIQ_SLOT_SIZE, KM_SLEEP);
	if (!area)
		return ENOMEM;
	vchiq_core_initialize();
	VCHIQ_SLOT_ZERO_T *z = vchiq_init_slots(area, size + VCHIQ_SLOT_SIZE - 1);
	int valid = z && !((uintptr_t)z & (VCHIQ_SLOT_SIZE - 1)) &&
	    le32toh(z->magic) == VCHIQ_MAGIC &&
	    le32toh(z->slot_size) == VCHIQ_SLOT_SIZE &&
	    le32toh(z->slot_zero_size) == sizeof(*z) &&
	    le32toh(z->master.slot_last) + 1 == le32toh(z->slave.slot_sync) &&
	    le32toh(z->slave.slot_last) + 1 == VCHIQ_SLOT_ZERO_SLOTS + 64;
	if (valid) {
		test_slots = z;
		test_waits = 0;
		z->slave.initialised = htole32(1);
		valid = raven_vchiq_wait_master(z, 10, fake_wait) == ETIMEDOUT &&
		    test_waits == 10 &&
		    raven_vchiq_wait_master(z, 15, fake_wait) == 0 &&
		    raven_vchiq_wait_master(z, 0, fake_wait) == 0 &&
		    test_waits == 25;
		test_slots = NULL;
	}
	kmem_free(area, size + VCHIQ_SLOT_SIZE);
	return valid ? 0 : EIO;
}
extern int raven_audio_fill(void *, size_t);
extern int raven_audio_idle(void);
extern int raven_audio_irq_start(int (*)(void *), void *);
static struct proc process = { .p_pid = 1 };

struct lwp *
raven_audio_lwp(void)
{
	struct lwp *l = kmem_zalloc(sizeof(*l), KM_SLEEP);
	if (l)
		l->l_proc = &process;
	return l;
}

void
raven_audio_lwp_free(struct lwp *l)
{
	kmem_free(l, sizeof(*l));
}
static struct vchiq_softc vc;
static const struct audio_hw_if *hw;
static void *cookie;
static uint8_t samples[2][7680] __aligned(64);
/* The pre-START callback follows submission of block zero. The next
 * block the worker will submit is block one, then zero, then one. */
static unsigned refill = 1;
static unsigned callbacks;
static audio_params_t params = { .sample_rate = 48000, .channels = 2,
    .precision = 16, .validbits = 16, .encoding = AUDIO_ENCODING_SLINEAR_LE };
/* Protected by the donor interrupt lock. Never block the VCHIQ completion
 * thread on a STOP message or take the thread lock from the callback. */
static kcondvar_t idle_cv;
static bool stop_requested, suspended;

device_t
audio_attach_mi(const struct audio_hw_if *ops, void *arg, device_t dev)
{
	hw = ops;
	cookie = arg;
	return dev;
}

int
audio_query_format(const struct audio_format *formats, int count,
    audio_format_query_t *query)
{
	int index = 0;
	for (int i = 0; i < count; ++i) {
		if (AUFMT_IS_VALID(&formats[i]) && index++ == query->index) {
			query->fmt = formats[i];
			return 0;
		}
	}
	return EINVAL;
}

static int
headphones(void)
{
	for (int index = 0; ; ++index) {
		mixer_devinfo_t info = { .index = index };
		if (hw->query_devinfo(cookie, &info) != 0)
			return ENODEV;
		if (info.type != AUDIO_MIXER_ENUM ||
		    strcmp(info.label.name, AudioNselect) != 0)
			continue;
		for (int i = 0; i < info.un.e.num_mem; ++i) {
			if (strcmp(info.un.e.member[i].label.name, AudioNheadphone))
				continue;
			mixer_ctrl_t control = { .dev = index, .type = AUDIO_MIXER_ENUM };
			control.un.ord = info.un.e.member[i].ord;
			return hw->set_port(cookie, &control);
		}
		return ENODEV;
	}
}

static void
played(void *arg)
{
	/* NetBSD calls once while prefilling, before START, then on completion. */
	(void)arg;
	if (raven_audio_fill(samples[refill], sizeof(samples[0])) && !stop_requested) {
		stop_requested = true;
		cv_signal(&idle_cv);
	}
	refill ^= 1;
	__atomic_add_fetch(&callbacks, 1, __ATOMIC_RELEASE);
}

static int
start_locked(void)
{
	/* The donor always submits block zero before its prefill callback. */
	memset(samples, 0, sizeof(samples));
	refill = 1;
	return hw->trigger_output(cookie, samples, samples + 2, sizeof(samples[0]),
	    played, &vc, &params);
}

void
raven_audio_idle_worker(void *arg)
{
	(void)arg;
	kmutex_t *intr, *thread;
	hw->get_locks(cookie, &intr, &thread);
	for (;;) {
		mutex_enter(intr);
		while (!stop_requested)
			cv_wait(&idle_cv, intr);
		mutex_exit(intr);

		mutex_enter(thread);
		mutex_enter(intr);
		if (stop_requested && !suspended && raven_audio_idle()) {
			/* halt_output detaches the callback even on a queue error. */
			int error = hw->halt_output(cookie);
			suspended = true;
			if (error)
				printf("vcaudio: halt failed: %d\n", error);
		}
		stop_requested = false;
		mutex_exit(intr);
		mutex_exit(thread);
	}
}

int
raven_audio_resume(void)
{
	kmutex_t *intr, *thread;
	int error = 0;
	hw->get_locks(cookie, &intr, &thread);
	mutex_enter(thread);
	mutex_enter(intr);
	stop_requested = false;
	if (suspended && !raven_audio_idle()) {
		error = start_locked();
		if (!error)
			suspended = false;
	}
	mutex_exit(intr);
	mutex_exit(thread);
	return error;
}

unsigned
raven_audio_callbacks(void)
{
	return __atomic_load_n(&callbacks, __ATOMIC_ACQUIRE);
}

int
raven_audio_attach(void *parent, void *child, void **private, uintptr_t doorbell,
    bus_dma_tag_t tag)
{
	vc.sc_dev = parent;
	vc.sc_ioh = doorbell;
	vchiq_platform_attach(tag);
	vchiq_set_softc(&vc);
	vchiq_core_initialize();
	int error = raven_audio_irq_start(vchiq_intr, &vc);
	if (error)
		return error;
	if (vchiq_init() != 0)
		return EIO;
	struct vchiq_attach_args args = { .vaa_name = "AUDS" };
	*private = kmem_zalloc(vcaudio_ca.ca_devsize, KM_SLEEP);
	if (!*private)
		return ENOMEM;
	vcaudio_ca.ca_attach(parent, child, &args);
	if (!hw)
		return ENODEV;
	kmutex_t *intr, *thread;
	hw->get_locks(cookie, &intr, &thread);
	cv_init(&idle_cv, "audsidle");
	audio_filter_reg_t filter = {0};
	mutex_enter(thread);
	error = headphones();
	if (!error)
		error = hw->set_format(cookie, AUMODE_PLAY, &params, NULL, &filter, NULL);
	if (!error && hw->round_blocksize(cookie, sizeof(samples[0]), AUMODE_PLAY,
	    &params) != sizeof(samples[0]))
		error = EINVAL;
	if (!error) {
		mutex_enter(intr);
		error = start_locked();
		mutex_exit(intr);
	}
	mutex_exit(thread);
	return error;
}
