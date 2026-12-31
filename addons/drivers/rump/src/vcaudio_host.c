/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 * Raven host services for NetBSD's in-kernel AUDS client.
 */
#include <rump_kpi.h>
#include <sys/bus.h>
#include <raven_host_syscall.h>
#define RUMP__CURLWP_PRIVATE 1
#include <rump/rumpuser.h>

enum { SLOTS = 3, PCM = 4, SLOT_BYTES = 512 * 1024 };
extern int raven_audio_attach(void *, void *, void **, uintptr_t, bus_dma_tag_t);
extern unsigned raven_audio_callbacks(void);
extern void raven_audio_idle_worker(void *);
extern struct lwp *raven_audio_lwp(void);
extern void raven_audio_lwp_free(struct lwp *);
extern int raven_audio_prepare(void *);
extern int raven_audio_serve(void);
extern int vchiq_events_init(void);
extern int vchiq_publish_slots(void);
extern void vchiq_wait_event(void);
static uint32_t slot_address;
static void *slot_base;
extern int raven_vchiq_wait_master(void *, unsigned, void (*)(void));

static void
wait_one_ms(void)
{
	delay(1000);
}

/* OPEN transfers its attachment. Keep the original for audiod restarts. */
int
raven_pcm_duplicate(void)
{
	return raven_syscall2(RAVEN_SYSCALL_HANDLE_DUP, PCM, 0xffffffffU);
}
static struct device parent = { .dv_xname = "vchiq0" };
static struct device child = { .dv_xname = "vcaudio0" };
static const int page_size = 4096, page_mask = 4095;
const int *const uvmexp_pagesize = &page_size;
const int *const uvmexp_pagemask = &page_mask;
const int schedppq = 1;

struct worker {
	struct lwp *lwp;
	void (*fn)(void *);
	void *arg;
};

struct lwp *
rump_lwproc_curlwp_hypercall(void)
{
	return rumpuser_curlwp();
}

static void *
run(void *arg)
{
	struct worker worker = *(struct worker *)arg;
	free(arg);
	rumpuser_curlwpop(RUMPUSER_LWP_SET, worker.lwp);
	worker.fn(worker.arg);
	rumpuser_curlwpop(RUMPUSER_LWP_CLEAR, worker.lwp);
	raven_audio_lwp_free(worker.lwp);
	return NULL;
}

int
kthread_create(int priority, int flags, void *cpu, void (*fn)(void *),
    void *arg, struct lwp **result, const char *fmt, ...)
{
	(void)flags;
	if (cpu || !fn)
		return EINVAL;
	char name[32];
	va_list ap;
	va_start(ap, fmt);
	vsnprintf(name, sizeof(name), fmt, ap);
	va_end(ap);
	struct worker *worker = calloc(1, sizeof(*worker));
	if (!worker)
		return ENOMEM;
	struct lwp *lwp = raven_audio_lwp();
	if (!lwp) {
		free(worker);
		return ENOMEM;
	}
	*worker = (struct worker){ lwp, fn, arg };
	if (result)
		*result = lwp;
	int error = rumpuser_thread_create(run, worker, name, 0, priority, -1, NULL);
	if (error) {
		if (result)
			*result = NULL;
		free(worker);
		raven_audio_lwp_free(lwp);
	}
	return error;
}

static int (*interrupt)(void *);
static void
irq_loop(void *arg)
{
	for (;;) {
		vchiq_wait_event();
		interrupt(arg);
	}
}

int
raven_audio_irq_start(int (*fn)(void *), void *arg)
{
	interrupt = fn;
	return kthread_create(0, 0, NULL, irq_loop, arg, NULL, "vchiq-irq");
}

void
bcmmbox_write(uint8_t channel, uint32_t address)
{
	if (channel != 3 || address != slot_address || vchiq_publish_slots() != 0)
		panic("vchiq mailbox rejected");
	if (raven_vchiq_wait_master(slot_base, 2000, wait_one_ms))
		panic("vchiq: VideoCore master not ready after 2000 waits");
	rump_host_printf("vchiq: VideoCore master ready\n");
}

void *audio_private(device_t dev) __asm__("device_private");
/* The inline host helper has the same assembler name as this exported
 * function. Calling it here can compile to a branch back to this entry. */
void *audio_private(device_t dev) { return dev ? dev->dv_private : NULL; }
void *kmem_intr_alloc(size_t size, int flags) { return kmem_alloc(size, flags); }
void *kmem_intr_zalloc(size_t size, int flags) { return kmem_zalloc(size, flags); }
void kmem_intr_free(void *p, size_t size) { kmem_free(p, size); }
void mutex_spin_enter(kmutex_t *m) { mutex_enter(m); }
void mutex_spin_exit(kmutex_t *m) { mutex_exit(m); }
int cv_wait_sig(kcondvar_t *cv, kmutex_t *m) { cv_wait(cv, m); return 0; }
void atomic_add_int(volatile unsigned *p, int v) { __atomic_fetch_add(p, v, __ATOMIC_SEQ_CST); }
void atomic_inc_uint(volatile unsigned *p) { atomic_add_int(p, 1); }
unsigned atomic_inc_uint_nv(volatile unsigned *p) { return __atomic_add_fetch(p, 1, __ATOMIC_SEQ_CST); }
unsigned atomic_dec_uint_nv(volatile unsigned *p) { return __atomic_sub_fetch(p, 1, __ATOMIC_SEQ_CST); }
unsigned atomic_swap_uint(volatile unsigned *p, unsigned v) { return __atomic_exchange_n(p, v, __ATOMIC_SEQ_CST); }
unsigned atomic_cas_uint(volatile unsigned *p, unsigned old, unsigned v)
{
	__atomic_compare_exchange_n(p, &old, v, false, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
	return old;
}
void membar_sync(void) { __asm__ volatile("dmb sy" ::: "memory"); }
void membar_consumer(void) { membar_sync(); }
void membar_producer(void) { membar_sync(); }
#undef aprint_error_dev
void aprint_error_dev(device_t dev, const char *format, ...)
{
	va_list args;
	rump_host_printf("%s: ", device_xname(dev));
	va_start(args, format);
	rump_host_vprintf(format, args);
	va_end(args);
}
void printf_tolog(const char *format, ...)
{
	va_list args;
	va_start(args, format);
	rump_host_vprintf(format, args);
	va_end(args);
}
void microuptime(struct timeval *tv)
{
	int64_t sec;
	long ns;
	if (rumpuser_clock_gettime(RUMPUSER_CLOCK_ABSMONO, &sec, &ns))
		panic("vchiq: monotonic clock unavailable");
	tv->tv_sec = sec;
	tv->tv_usec = ns / 1000;
}
int tvtohz(const struct timeval *tv)
{
	uint64_t ticks = (uint64_t)tv->tv_sec * 1000 + (tv->tv_usec + 999) / 1000;
	return ticks > INT_MAX ? INT_MAX : (int)ticks;
}

/* AUDS queues its PCM inline. No user process can register a bulk page list. */
int kcopy(const void *src, void *dst, size_t n) { memmove(dst, src, n); return 0; }
int copyout_proc(void *proc, const void *src, void *dst, size_t n)
{
	(void)proc; (void)src; (void)dst; (void)n;
	return EFAULT;
}
void uvm_vsunlock(void *vm, void *buf, size_t len)
{
	(void)vm; (void)buf; (void)len;
	panic("vchiq: unexpected userspace bulk transfer");
}

extern int vchiq_event_test(void);
extern int raven_audio_pcm_test(void);
extern int raven_vchiq_slots_test(void);
extern int raven_device_private_test(void *, void *);

int
main(int argc, char **argv)
{
	struct { uint64_t bus, length; uint32_t flags, pad; } info;
	if (rump_host_runtime_init() != 0)
		return 1;
	struct lwp *main_lwp = raven_audio_lwp();
	if (!main_lwp)
		return 1;
	rumpuser_curlwpop(RUMPUSER_LWP_SET, main_lwp);
	if (argc == 2 && !strcmp(argv[1], "--selftest")) {
		child.dv_private = &parent;
		if (raven_device_private_test(&child, &parent))
			panic("vcaudio: device_private ABI failed");
		child.dv_private = NULL;
		rump_host_printf("vcaudio: donor device_private passed\n");
		if (raven_vchiq_slots_test())
			panic("vchiq: NetBSD slot layout failed");
		rump_host_printf("vchiq: NetBSD core and slot layout passed\n");
		rump_host_printf("vchiq: delayed master and timeout passed\n");
		if (vchiq_event_test() || raven_audio_pcm_test())
			panic("vcaudio: selftest failed");
		rump_host_printf("vcaudio: worker, events and PCM passed\n");
		return 0;
	}
	if (raven_syscall2(RAVEN_SYSCALL_DMA_INFO, SLOTS, (long)&info) < 0 ||
	    info.length != SLOT_BYTES || info.flags != 4 ||
	    info.bus < 0xc0000000ULL || info.bus > 0x100000000ULL - SLOT_BYTES ||
	    (info.bus & 4095))
		panic("vchiq: invalid coherent DMA grant");
	slot_address = info.bus;
	if (vchiq_events_init())
		panic("vchiq: missing platform events");
	void *slots = rump_host_map(SLOTS, SLOT_BYTES, 1);
	void *pcm = rump_host_map(PCM, 32768, 1);
	if (!slots || !pcm || raven_audio_prepare(pcm))
		panic("vchiq: failed to prepare PCM or platform connection");
	rump_host_dma_configure(SLOTS, slots, SLOT_BYTES, info.bus);
	slot_base = slots;
	bus_dma_tag_t tag = NULL;
	if (bus_dma_tag_create(NULL, 4096, 0, 0, BUS_SPACE_MAXADDR,
	    NULL, NULL, SLOT_BYTES, 1, SLOT_BYTES, 0, NULL, NULL, &tag))
		panic("vchiq: DMA tag creation failed");
	int error = raven_audio_attach(&parent, &child, &child.dv_private, 0, tag);
	if (error)
		panic("vcaudio: attach failed: %d", error);
	for (int i = 0; i < 200 && raven_audio_callbacks() < 2; ++i)
		delay(10000);
	if (raven_audio_callbacks() < 2)
		panic("vcaudio: no AUDS completion");
	rump_host_printf("vcaudio: headphone playback, AUDS completion received\n");
	if (kthread_create(0, 0, NULL, raven_audio_idle_worker, NULL, NULL, "auds-idle"))
		panic("vcaudio: cannot start idle worker");
	return raven_audio_serve();
}
