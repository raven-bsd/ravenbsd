/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* Check the kernel header in isolation before other headers supply these types. */
#include <sys/stdint.h>

_Static_assert(sizeof(uint8_t) == 1 && UINT8_MAX == 0xff, "DTrace byte width");
_Static_assert(sizeof(uint16_t) == 2 && sizeof(uint32_t) == 4 &&
    UINT32_MAX == UINT32_C(0xffffffff), "DTrace field widths");
_Static_assert(sizeof(uint64_t) == 8 &&
    ((uint64_t)UINT16_MAX << 48) == UINT64_C(0xffff000000000000),
    "DTrace quantize mask");
_Static_assert(INT64_MIN == -INT64_MAX - 1 &&
    UINT64_MAX == UINT64_C(0xffffffffffffffff), "DTrace DIF bounds");
_Static_assert(sizeof(uintptr_t) == sizeof(void *) && sizeof(uintptr_t) == 8 &&
    UINTPTR_MAX == UINT64_MAX && SIZE_MAX == UINTPTR_MAX, "Raven LP64 ABI");

#include <sys/processor.h>
#include <sys/ioccom.h>

_Static_assert((processorid_t)-1 < 0, "DTrace all-CPU sentinel must stay signed");
_Static_assert(_IOR('x', 12, processorid_t) == 0x4004780cUL &&
    _IOWR('x', 13, processorid_t) == 0xc004780dUL,
    "DTrace GO and STOP ioctl CPU payloads");

#include "../../../crates/raven-module/include/raven_module.h"
#include "clock.h"
#include "dif_arithmetic.h"
#include "dtrace_xoroshiro128_plus.h"

_Static_assert(NANOSEC == UINT64_C(1000000000) &&
    MSEC2NSEC(500) == INT64_C(500000000) &&
    MSEC2NSEC(-1) == -INT64_C(1000000), "DTrace clock units");
_Static_assert(P2ROUNDUP(UINT64_C(0x100000001), UINT32_C(8)) ==
    UINT64_C(0x100000008) && P2ROUNDUP(0x5600, 0x100) == 0x5600,
    "DIF scratch alignment uses the full address width");
_Static_assert(P2PHASEUP(0x1234, 0x100, 0x10) == 0x1310 &&
    P2PHASEUP(0x5600, 0x100, 0x10) == 0x5610 &&
    P2PHASEUP(0, 0x100, 0x10) == 0x10 &&
    P2PHASEUP(0x5610, 0x100, 0x10) == 0x5610, "DIF aggregation phase");
_Static_assert(IS_P2ALIGNED(0x100, 8) && !IS_P2ALIGNED(0x104, 8) &&
    ISP2(0) && ISP2(8) && !ISP2(9), "DOF donor alignment predicates");
#include <bits/errno.h>
#include <limits.h>
#include <sys/_mutex.h>
#include <sys/atomic.h>
#include <sys/callout.h>
#include <sys/cmn_err.h>
#include <sys/cpuvar.h>
#include <sys/cred.h>
#include <sys/eventhandler.h>
#include <sys/jail.h>
#include <sys/kdb.h>
#include <sys/kernel.h>
#include <sys/kmem.h>
#include <sys/lock.h>
#include <sys/proc.h>
#include <sys/random.h>
#include <sys/smp.h>
#include "engine_lifecycle.h"
#include "kernel_stack.h"
#include "probe_args.h"
#include "probe_kernel.h"
#include "probe_usercopy.h"
#include "user_stack.h"
#include "preload.h"
#include <sys/modctl.h>
#include <sys/systm.h>
#include <sys/taskq.h>
#include <sys/unr.h>

#define _KERNEL
#include <sys/ctype.h>
#undef _KERNEL
#include "strtolctype.h"

static int
check_probe_character_classes(void)
{
	for (int byte = -1; byte <= 255; byte++) {
		int digit = byte >= '0' && byte <= '9';
		int lower = byte >= 'a' && byte <= 'z';
		int upper = byte >= 'A' && byte <= 'Z';
		int hex = digit || (byte >= 'a' && byte <= 'f') ||
		    (byte >= 'A' && byte <= 'F');
		int space = byte == ' ' || byte == '\t' || byte == '\n' ||
		    byte == '\v' || byte == '\f' || byte == '\r';
		if (!!isdigit(byte) != digit || !!isxdigit(byte) != hex ||
		    !!isspace(byte) != space || !!lisalnum(byte) != (digit || lower || upper))
			return 0;
		if (digit && DIGIT(byte) != byte - '0')
			return 0;
		if (lower && (DIGIT(byte) != byte - 'a' + 10 || toupper(byte) != byte - 'a' + 'A'))
			return 0;
		if (upper && DIGIT(byte) != byte - 'A' + 10)
			return 0;
	}
	return MBASE == 36;
}

static volatile uint64_t initialized = 0x726176656e;
static volatile uint64_t uninitialized;
static const struct raven_module_api_v1 *kernel;
static struct callout cleaner;
static struct callout cancelled;
static unsigned callout_fires;
static unsigned cancelled_fires;
static taskq_t *fixture_tasks;
static taskqid_t first_task_id;
static taskqid_t second_task_id;
static unsigned task_state;
static int cross_call_ok;
static unsigned task_order_error;
static linker_file_t loaded_file;
static unsigned unload_attempts;
static unsigned process_forks, process_retires, process_callback_error;
static uint64_t process_marker;

static void
fixture_process_change(const void *process, const void *child)
{
	void *state = kernel->process_helper_get(process);
	if (child != NULL) {
		if (process_forks == 0 && state == NULL) {
			kernel->process_helper_set(process, &process_marker);
			state = kernel->process_helper_get(process);
		}
		if (state != &process_marker || kernel->process_helper_get(child) != NULL)
			process_callback_error = 1;
		kernel->process_helper_set(child, &process_marker);
		process_forks++;
	} else if (state != NULL) {
		if (state != &process_marker)
			process_callback_error = 1;
		kernel->process_helper_set(process, NULL);
		process_retires++;
	}
}
static unsigned debugger_messages;
static unsigned engine_starts;
static unsigned engine_stops;
static const struct raven_module_api_v1 *engine_fixture_api;

static int
check_engine_units(void)
{
	struct mtx lock;
	raven_dtrace_mtx_init(&lock, "test unit arena");
	struct unrhdr *arena = new_unrhdr(INT_MAX - 5, INT_MAX, &lock);
	if (arena == NULL) {
		mtx_destroy(&lock);
		return 0;
	}
	const int low = INT_MAX - 5;
	int ok = 1;
	for (int offset = 0; offset < 6; offset++)
		ok = (alloc_unr(arena) == low + offset) && ok;
	ok = (alloc_unr(arena) == -1) && ok;
	free_unr(arena, low + 3);
	free_unr(arena, low + 1);
	free_unr(arena, low + 2);
	ok = (alloc_unr(arena) == low + 1) && ok;
	ok = (alloc_unr(arena) == low + 2) && ok;
	ok = (alloc_unr(arena) == low + 3) && ok;
	for (int offset = 0; offset < 6; offset++)
		free_unr(arena, low + offset);
	ok = (alloc_unr(arena) == low) && ok;
	free_unr(arena, low);
	delete_unrhdr(arena);
	mtx_destroy(&lock);
	return ok;
}

static int
fixture_engine_start(void)
{
	if (hz == 0 || mp_ncpus != 4 || MUTEX_HELD(&cpu_lock))
		return EINVAL;
	if (!check_engine_units())
		return EINVAL;
	uint64_t before = engine_fixture_api->monotonic_ns();
	uint64_t monotonic = dtrace_gethrtime();
	uint64_t realtime = dtrace_gethrestime();
	if (monotonic < before || monotonic > engine_fixture_api->monotonic_ns() ||
	    realtime < UINT64_C(1735787045000000000) ||
	    realtime >= UINT64_C(1735787105000000000))
		return EINVAL;
	void *object = kmem_alloc(16, KM_SLEEP);
	kmem_free(object, 16);
	return ++engine_starts == 1 ? EAGAIN : 0;
}

static int
fixture_engine_stop(void)
{
	if (mp_ncpus != 4 || CRED() == NULL)
		return EINVAL;
	return ++engine_stops == 1 ? EBUSY : 0;
}

static int
check_engine_lifecycle(const struct raven_module_api_v1 *api)
{
	engine_fixture_api = api;
	return raven_dtrace_activate(api, fixture_engine_start) == EAGAIN &&
	    raven_dtrace_deactivate(fixture_engine_stop) == ENXIO &&
	    raven_dtrace_activate(api, fixture_engine_start) == 0 &&
	    raven_dtrace_deactivate(fixture_engine_stop) == EBUSY &&
	    raven_dtrace_activate(api, fixture_engine_start) == EBUSY &&
	    raven_dtrace_deactivate(fixture_engine_stop) == 0 &&
	    raven_dtrace_deactivate(fixture_engine_stop) == ENXIO &&
	    engine_starts == 2 && engine_stops == 2;
}

static int
check_dif_registers(void)
{
	if (raven_dtrace_cpu_init(kernel) != 0)
		return 0;
	cpu_core_t *cpu = &cpu_core[curcpu];
#if defined(__aarch64__)
	const uint64_t out_of_range = UINT64_C(1) << 32;
	int ok = raven_dtrace_dif_register(true, 0) == 0x100 &&
	    raven_dtrace_dif_register(true, 1) == 0 &&
	    raven_dtrace_dif_register(true, 29) == 0x400100 &&
	    raven_dtrace_dif_register(false, 30) == 0x230 &&
	    raven_dtrace_dif_register(true, 31) == 0x4000f0 &&
	    raven_dtrace_dif_register(false, 32) == 0x232 &&
	    cpu->cpuc_dtrace_flags == 0;
#else
	const uint64_t out_of_range = (UINT64_C(1) << 32) + 19;
	/* Exercise both the legacy indices and the extended AMD64 indices. */
	int ok = raven_dtrace_dif_register(true, 11) == 0x114 &&
	    raven_dtrace_dif_register(true, 19 + 14) == 0x114 &&
	    raven_dtrace_dif_register(true, 19 + 8) == 0 &&
	    raven_dtrace_dif_register(false, 19) == 0x200 &&
	    raven_dtrace_dif_register(true, 7) == 0x4000f0 &&
	    raven_dtrace_dif_register(true, 17) == 0x4000f0 &&
	    raven_dtrace_dif_register(false, 14) == 0x221 &&
	    cpu->cpuc_dtrace_flags == 0;
	/* Raven's frame does not save segment selectors other than CS and SS. */
	ok = ok && raven_dtrace_dif_register(true, 0) == 0 &&
	    cpu->cpuc_dtrace_flags == CPU_DTRACE_ILLOP;
	cpu->cpuc_dtrace_flags = 0;
#endif
	ok = ok && raven_dtrace_dif_register(true, out_of_range) == 0 &&
	    cpu->cpuc_dtrace_flags == CPU_DTRACE_ILLOP;
	raven_dtrace_cpu_fini();
	return ok;
}

/* The fixture links the probe argument adapter without the engine entry. */
uint32_t dtrace_probeid_error = 1234;
static int error_probe_seen;

void
dtrace_probe(uint32_t id, uintptr_t state, uintptr_t epid, uintptr_t which,
    uintptr_t fault, uintptr_t offset)
{
	uintptr_t cookie;
	if (!raven_dtrace_probe_enter(id == dtrace_probeid_error, &cookie))
		return;
	error_probe_seen = state == 0x1122 && epid == 0x3344 && which == 9 &&
	    fault == 2 && offset == (uintptr_t)-1 &&
	    cpu_core[curcpu].cpuc_dtrace_error_value == 0x7890;
	raven_dtrace_probe_exit(cookie);
}

static int
check_probe_arguments(void)
{
	if (raven_dtrace_cpu_init(kernel) != 0)
		return 0;
	uintptr_t cookie;
	if (!raven_dtrace_probe_enter(false, &cookie)) {
		raven_dtrace_cpu_fini();
		return 0;
	}
	cpu_core_t *cpu = &cpu_core[curcpu];
#if defined(__aarch64__)
	int ok = dtrace_getarg(0, 0) == 0x200 && dtrace_getarg(8, 0) == 0x1234;
#else
	int ok = dtrace_getarg(0, 0) == 0x211 && dtrace_getarg(6, 0) == 0x1234;
#endif
	ok = ok && cpu->cpuc_dtrace_flags == 0;
	ok = ok && dtrace_getarg(-1, 0) == 0 &&
	    cpu->cpuc_dtrace_flags == CPU_DTRACE_ILLOP;
	cpu->cpuc_dtrace_flags = 0;
	ok = ok && dtrace_getarg(INT32_MAX, 0) == 0 &&
	    cpu->cpuc_dtrace_flags == CPU_DTRACE_BADADDR;
	cpu->cpuc_dtrace_error_value = 0x1234;
	dtrace_probe_error((struct dtrace_state *)0x1122, 0x3344, 9, 2, -1, 0x7890);
	ok = ok && error_probe_seen && cpu->cpuc_dtrace_error_value == 0x1234 &&
	    cpu->cpuc_dtrace_depth == 1;
	raven_dtrace_probe_exit(cookie);
	raven_dtrace_cpu_fini();
	return ok;
}

static int
check_dif_kernel_stack(void)
{
	if (raven_dtrace_cpu_init(kernel) != 0)
		return 0;
	uintptr_t pcs[3] = {UINTPTR_MAX, UINTPTR_MAX, UINTPTR_MAX};
	dtrace_getpcstack(pcs, 2, 0, NULL);
	int ok = pcs[0] != 0 && pcs[1] != 0 && pcs[0] != pcs[1] &&
	    pcs[2] == UINTPTR_MAX && dtrace_getstackdepth(0) >= 2 &&
	    dtrace_caller(0) == UINTPTR_MAX;
	dtrace_getpcstack(pcs, 2, INT32_MAX, NULL);
	ok = ok && pcs[0] == 0 && pcs[1] == 0 && pcs[2] == UINTPTR_MAX;
	raven_dtrace_cpu_fini();
	return ok;
}

static int
check_dif_vtime(void)
{
	if (raven_dtrace_cpu_init(kernel) != 0)
		return 0;
	if (!raven_dtrace_vtime_supported()) {
		raven_dtrace_cpu_fini();
		return 0;
	}
	uintptr_t cookie;
	if (!raven_dtrace_probe_enter(false, &cookie)) {
		raven_dtrace_cpu_fini();
		return 0;
	}

	raven_dtrace_vtime_pause();
	uint64_t before = raven_dtrace_vtime_ns();
	uint64_t deadline = kernel->monotonic_ns() + 500000;
	while (kernel->monotonic_ns() < deadline)
		;
	int ok = before != 0 && raven_dtrace_vtime_ns() == before;
	raven_dtrace_vtime_resume();
	deadline = kernel->monotonic_ns() + 500000;
	while (kernel->monotonic_ns() < deadline)
		;
	ok = ok && raven_dtrace_vtime_ns() - before >= 500000;

	raven_dtrace_probe_exit(cookie);
	raven_dtrace_cpu_fini();
	return ok;
}

static int
check_dif_process_context(void)
{
	if (raven_dtrace_cpu_init(kernel) != 0)
		return 0;
	bool matches = false;
	struct raven_module_thread_ids ids;
	struct proc *owner = NULL;
	if (raven_dtrace_progeny_of(0, &matches) != 0 || !matches ||
	    raven_dtrace_progeny_of(-1, &matches) != 0 || matches ||
	    raven_dtrace_post_signal(UINT64_C(1) << 32) != EINVAL ||
	    raven_dtrace_post_signal(0) != EINVAL ||
	    raven_dtrace_post_signal(17) != ESRCH ||
	    raven_dtrace_thread_ids(&ids) != 0 ||
	    raven_dtrace_helper_owner((int32_t)ids.pid, &owner) != 0 || owner == NULL ||
	    raven_dtrace_helper_owner((int32_t)ids.pid + 1, &owner) != ENOTSUP ||
	    owner != NULL || raven_dtrace_helper_owner(-1, &owner) != EINVAL) {
		raven_dtrace_cpu_fini();
		return 0;
	}
	uint8_t buffer[32];
	size_t written = 0;
	__builtin_memset(buffer, 0x5a, sizeof(buffer));
	int ok = raven_dtrace_errno() == EINVAL &&
	    raven_dtrace_copy_exec(true, buffer, 1, &written) == ENOSPC &&
	    written == 0 && buffer[0] == 0x5a &&
	    raven_dtrace_copy_exec(false, buffer, 5, &written) == 0 &&
	    written == 5 && __builtin_memcmp(buffer, "fixt", written) == 0 &&
	    buffer[written] == 0x5a &&
	    raven_dtrace_copy_exec(true, buffer, sizeof(buffer), &written) == 0 &&
	    written == sizeof("alias\0a\0\0z") &&
	    __builtin_memcmp(buffer, "alias\0a\0\0z", written) == 0;
	raven_dtrace_cpu_fini();
	return ok;
}

static void
fixture_debugger(const char *reason, const char *message)
{
	if (__builtin_memcmp(reason, "dtrace", sizeof ("dtrace")) == 0 &&
	    __builtin_memcmp(message, "breakpoint action", sizeof ("breakpoint action")) == 0)
		++debugger_messages;
}

static bool
fixture_panicking(void)
{
	return true;
}

static int
check_optional_debugger(const struct raven_module_api_v1 *api)
{
	if (raven_dtrace_kernel_panicking())
		return 0;
	kdb_enter(KDB_WHY_DTRACE, "breakpoint action");
	if (debugger_messages != 0)
		return 0;
	struct raven_module_api_v1 with_debugger = *api;
	with_debugger.debugger_enter = fixture_debugger;
	with_debugger.kernel_panicking = fixture_panicking;
	if (raven_dtrace_diagnostic_bind(&with_debugger) != 0)
		return 0;
	if (!raven_dtrace_kernel_panicking())
		return 0;
	kdb_enter(KDB_WHY_DTRACE, "breakpoint action");
	with_debugger.size = offsetof(struct raven_module_api_v1, debugger_enter);
	kdb_enter(KDB_WHY_DTRACE, "breakpoint action");
	return raven_dtrace_diagnostic_bind(api) == 0 && debugger_messages == 1;
}

static void
fixture_loaded(void *argument, linker_file_t file)
{
	(void)argument;
	if (file->name_length == 7 && __builtin_memcmp(file->name, "fixture", 7) == 0 &&
	    file->nenabled == 0)
		loaded_file = file;
}

static void
fixture_unload_try(void *argument, linker_file_t file, int *error)
{
	(void)argument;
	if (file != loaded_file) {
		*error = EINVAL;
		return;
	}
	if (++unload_attempts == 1)
		*error = EBUSY;
}

struct cross_call_visits {
	unsigned mask;
	unsigned completed;
	uint64_t thread_sequence[4];
};

static void
fixture_cross_call(void *argument)
{
	struct cross_call_visits *visits = argument;
	uint32_t cpu = kernel->current_cpu();
	if (cpu < 4)
		visits->thread_sequence[cpu] = raven_dtrace_thread_sequence();
	__atomic_fetch_or(&visits->mask, 1U << cpu, __ATOMIC_RELAXED);
	__atomic_fetch_add(&visits->completed, 1, __ATOMIC_RELAXED);
}

static int
check_probe_context(void)
{
#if defined(__aarch64__)
	const uintptr_t irq_bit = 1U << 7;
	const uintptr_t enabled = 0;
#else
	const uintptr_t irq_bit = 1U << 9;
	const uintptr_t enabled = irq_bit;
#endif
	uintptr_t baseline = dtrace_interrupt_disable();
	dtrace_interrupt_enable(baseline);
	uintptr_t outer;
	if (!raven_dtrace_probe_enter(0, &outer))
		return 0;
	uintptr_t rejected;
	int ok = (outer & irq_bit) == enabled && (baseline & irq_bit) == enabled;
	if (raven_dtrace_probe_enter(0, &rejected)) {
		ok = 0;
		raven_dtrace_probe_exit(rejected);
	}
	uintptr_t inner;
	if (raven_dtrace_probe_enter(1, &inner)) {
		ok = ok && (inner & irq_bit) != enabled;
		if (raven_dtrace_probe_enter(1, &rejected)) {
			ok = 0;
			raven_dtrace_probe_exit(rejected);
		}
		raven_dtrace_probe_exit(inner);
	} else {
		ok = 0;
	}
	if (raven_dtrace_probe_enter(0, &rejected)) {
		ok = 0;
		raven_dtrace_probe_exit(rejected);
	}
	raven_dtrace_probe_exit(outer);
	uintptr_t restored = dtrace_interrupt_disable();
	dtrace_interrupt_enable(restored);
	return ok && (restored & irq_bit) == (baseline & irq_bit);
}

static void
fixture_task(void *argument)
{
	unsigned expected = *(const unsigned *)argument;
	if (task_state != expected)
		task_order_error = 1;
	if (expected == 0 && raven_dtrace_cpu_init(kernel) == 0) {
		if (!check_probe_context())
			task_order_error = 1;
		struct cross_call_visits visits = {0};
		int invalid = raven_dtrace_cpu_call(4, fixture_cross_call, &visits);
		int missing = raven_dtrace_cpu_call(0, NULL, &visits);
		int remote = raven_dtrace_cpu_call(3, fixture_cross_call, &visits);
		cross_call_ok = invalid == ENXIO && missing == EINVAL && remote == 0 &&
		    visits.mask == 0x8 && visits.completed == 1;
		visits = (struct cross_call_visits){0};
		int all = raven_dtrace_cpu_call(-1, fixture_cross_call, &visits);
		cross_call_ok = cross_call_ok && all == 0 &&
		    visits.mask == 0xf && visits.completed == 4;
		for (unsigned cpu = 0; cpu < 4; cpu++) {
			cross_call_ok = cross_call_ok && visits.thread_sequence[cpu] != 0;
			for (unsigned previous = 0; previous < cpu; previous++)
				cross_call_ok = cross_call_ok &&
				    visits.thread_sequence[previous] != visits.thread_sequence[cpu];
		}
		raven_dtrace_cpu_fini();
	}
	++task_state;
}

static const unsigned first_task = 0;
static const unsigned second_task = 1;

static void
fixture_clean(void *argument)
{
	unsigned *fires = argument;
	++*fires;
	if (*fires == 1)
		callout_reset(&cleaner, 1, fixture_clean, fires);
}

static void
fixture_cancelled(void *argument)
{
	unsigned *fires = argument;
	++*fires;
}
static uint64_t *scratch;
static cred_t *opener;

extern void *memcpy(void *, const void *, size_t);
extern void *memmove(void *, const void *, size_t);
extern void *memset(void *, int, size_t);
extern int memcmp(const void *, const void *, size_t);
extern void *memchr(const void *, int, size_t);
extern size_t strlen(const char *);
extern char *strcpy(char *, const char *);
extern char *strncpy(char *, const char *, size_t);
extern size_t strlcat(char *, const char *, size_t);
extern int strcmp(const char *, const char *);
extern int strncmp(const char *, const char *, size_t);
extern int check_dtrace_cdev(void);
extern int check_dtrace_kmem(const struct raven_module_api_v1 *);

static int
check_dtrace_modctl(void)
{
	/* Raven's authenticated name is a byte range, even if it ends in ".ko". */
	const char name[] = { 't', 'r', 'a', 'c', 'e', '.', 'k', 'o' };
	const char embedded[] = { 't', '\0', 'x' };
	char longest[64];
	char output[64];
	modctl_t module = { .name = name, .name_length = sizeof(name), .nenabled = 1 };
	linker_file_t file = &module;

	if (raven_dtrace_modctl_name(file, output, sizeof(output)) != 0 ||
	    memcmp(output, "trace.ko", sizeof("trace.ko")) != 0 ||
	    module.nenabled != 1)
		return 0;

	memset(longest, 'x', sizeof(longest));
	module.name = longest;
	module.name_length = sizeof(longest) - 1;
	if (raven_dtrace_modctl_name(file, output, sizeof(output)) != 0 ||
	    memcmp(output, longest, sizeof(longest) - 1) != 0 ||
	    output[sizeof(output) - 1] != '\0')
		return 0;
	module.name_length++;
	if (raven_dtrace_modctl_name(file, output, sizeof(output)) != ENAMETOOLONG)
		return 0;

	module.name = embedded;
	module.name_length = sizeof(embedded);
	return raven_dtrace_modctl_name(file, output, sizeof(output)) == EINVAL &&
	    memcmp(output, longest, sizeof(longest) - 1) == 0 &&
	    output[sizeof(output) - 1] == '\0';
}

static int
check_freestanding_imports(void)
{
	const unsigned char input[] = { 'a', 'b', 'c', 'd' };
	const unsigned char moved[] = { 'a', 'a', 'b', 'c' };
	unsigned char bytes[sizeof(input)];

	if (memset(bytes, 'x', sizeof(bytes)) != bytes ||
	    bytes[0] != 'x' || bytes[3] != 'x' ||
	    memcpy(bytes, input, sizeof(bytes)) != bytes ||
	    memcmp(bytes, input, sizeof(bytes)) != 0)
		return 0;
	return memmove(bytes + 1, bytes, sizeof(bytes) - 1) == bytes + 1 &&
	    memcmp(bytes, moved, sizeof(bytes)) == 0 &&
	    memcmp(bytes, input, sizeof(bytes)) < 0;
}

static int
check_dtrace_atomics(void)
{
	uint32_t value = 42;
	void *pointer = &value;

	dtrace_membar_producer();
	if (dtrace_cas32(&value, 42, 43) != 42 || value != 43 ||
	    dtrace_cas32(&value, 42, 44) != 43 || value != 43)
		return 0;
	if (dtrace_casptr(&pointer, NULL, &pointer) != &value ||
	    pointer != &value ||
	    dtrace_casptr(&pointer, &value, &pointer) != &value)
		return 0;
	dtrace_membar_consumer();
	return pointer == &pointer;
}

static int
check_dtrace_rand(void)
{
	uint64_t state[2] = { 1, 2 };
	uint64_t jumped[2] = { 0, 0 };

	if (dtrace_xoroshiro128_plus_next(state) != 3 ||
	    state[0] != UINT64_C(0x008000000000c003) ||
	    state[1] != UINT64_C(0x0000003000000000))
		return 0;
	state[0] = 1;
	state[1] = 2;
	dtrace_xoroshiro128_plus_jump(state, jumped);
	return jumped[0] == UINT64_C(0x814146b67b285f30) &&
	    jumped[1] == UINT64_C(0x7f6ff236623b4e25) &&
	    dtrace_xoroshiro128_plus_next(jumped) == UINT64_C(0x00b138ecdd63ad55);
}

static int
check_dtrace_usercopy(void)
{
	/* Mapped read/write, unmapped, and mapped read-only by the boot selftest. */
	void *rw = (void *)0x400000;
	void *hole = (void *)0x401000;
	void *ro = (void *)0x402000;
	void *last = (void *)0x400fff;
	const uint32_t value = UINT32_C(0x12345678);
	uint32_t received;

	if (copyin(NULL, NULL, 0) != 0 || copyout(NULL, NULL, 0) != 0 ||
	    copyin(&value, &received, sizeof(received)) != EFAULT ||
	    copyout(&value, &received, sizeof(value)) != EFAULT ||
	    copyin((void *)(UINTPTR_MAX - 1), &received, sizeof(received)) != EFAULT)
		return 2;
	if (copyout(&value, rw, sizeof(value)) != 0 ||
	    copyin(rw, &received, sizeof(received)) != 0 || received != value)
		return 3;
	if (copyin(hole, &received, sizeof(received)) != EFAULT ||
	    copyout(&value, hole, sizeof(value)) != EFAULT ||
	    copyin(last, &received, sizeof(received)) != EFAULT ||
	    copyout(&value, last, sizeof(value)) != EFAULT)
		return 4;
	if (copyout(&value, ro, sizeof(value)) != EFAULT ||
	    copyin(ro, &received, sizeof(received)) != 0 || received != 0)
		return 5;
	if (copyin(rw, &received, sizeof(received)) != 0 || received != value)
		return 6;
	return 0;
}

static int
check_probe_usercopy(void)
{
	if (raven_dtrace_cpu_init(kernel) != 0)
		return 0;
	uintptr_t cookie;
	if (!raven_dtrace_probe_enter(false, &cookie)) {
		raven_dtrace_cpu_fini();
		return 0;
	}
	cpu_core_t *cpu = &cpu_core[curcpu];
	volatile uint16_t *flags = &cpu->cpuc_dtrace_flags;
	const uintptr_t rw = 0x400000, hole = 0x401000, ro = 0x402000, cow = 0x403000;
	const uint64_t value = UINT64_C(0x0380fd4477665511);
	uint64_t received = 0;
	dtrace_copyout((uintptr_t)&value, rw, sizeof(value), flags);
	dtrace_copyin(rw, (uintptr_t)&received, sizeof(received), flags);
	int ok = *flags == 0 && received == value &&
	    dtrace_fuword8((void *)rw) == 0x11 &&
	    dtrace_fuword16((void *)(rw + 1)) == 0x6655 &&
	    dtrace_fuword32((void *)(rw + 2)) == UINT32_C(0xfd447766) &&
	    dtrace_fuword64((void *)rw) == value;

	char text[5] = "zzzz";
	dtrace_copyoutstr((uintptr_t)"A", hole - 2, sizeof(text), flags);
	dtrace_copyinstr(hole - 2, (uintptr_t)text, sizeof(text), flags);
	ok = ok && *flags == 0 && __builtin_memcmp(text, "A\0zz", 5) == 0;

	*flags = CPU_DTRACE_NOFAULT;
	received = dtrace_fuword64((void *)(hole - 4));
	ok = ok && received == 0 && *flags == (CPU_DTRACE_NOFAULT | CPU_DTRACE_BADADDR) &&
	    cpu->cpuc_dtrace_illval == hole;

	const uintptr_t refused[] = { ro, cow, UINTPTR_MAX - 2 };
	for (size_t i = 0; i < sizeof(refused) / sizeof(refused[0]); i++) {
		*flags = 0;
		dtrace_copyout((uintptr_t)&value, refused[i], sizeof(value), flags);
		ok = ok && *flags == CPU_DTRACE_BADADDR &&
		    cpu->cpuc_dtrace_illval == refused[i];
	}
	*flags = 0;
	ok = ok && dtrace_fuword64((void *)cow) == 0 && *flags == 0;
	uintptr_t device = 0x405000;
	ok = ok && dtrace_fuword8((void *)device) == 0 &&
	    *flags == CPU_DTRACE_BADADDR && cpu->cpuc_dtrace_illval == device;
	*flags = 0;
	dtrace_copyout(1, rw, sizeof(received), flags);
	ok = ok && *flags == CPU_DTRACE_BADADDR && cpu->cpuc_dtrace_illval == 1;
	raven_dtrace_probe_exit(cookie);
	raven_dtrace_cpu_fini();
	/* Ordinary copyout still resolves COW once outside the probe. */
	return ok && copyout(&value, (void *)cow, sizeof(value)) == 0 &&
	    copyin((void *)cow, &received, sizeof(received)) == 0 && received == value;
}

static int
check_probe_kernel_read(void)
{
	static const uint64_t source = UINT64_C(0x45327788552209aa);
	const uintptr_t unmapped_heap = UINT64_C(0xffffcffffffff000);
	const uintptr_t mmio_window = UINT64_C(0xffffd00000000000);
	uint64_t value = 0;
	return raven_dtrace_kernel_read((uintptr_t)&source, &value, sizeof(value)) == 0 &&
	    value == source &&
	    !raven_dtrace_kernel_range(mmio_window, sizeof(value)) &&
	    raven_dtrace_kernel_range(unmapped_heap, sizeof(value)) &&
	    raven_dtrace_kernel_read(unmapped_heap, &value, sizeof(value)) == EFAULT &&
	    raven_dtrace_kernel_read(1, &value, sizeof(value)) == EFAULT && value == source;
}

static int
check_dif_user_stack(void)
{
	const uint64_t caller = 0x404080;
	const uint64_t first[] = { 0x400120, 0x4040c0 };
	const uint64_t second[] = { 0, 0x404100 };
	if (copyout(&caller, (void *)0x4000f0, sizeof(caller)) != 0 ||
	    copyout(first, (void *)0x400100, sizeof(first)) != 0 ||
	    copyout(second, (void *)0x400120, sizeof(second)) != 0 ||
	    raven_dtrace_cpu_init(kernel) != 0)
		return 0;
	uintptr_t cookie;
	if (!raven_dtrace_probe_enter(false, &cookie)) {
		raven_dtrace_cpu_fini();
		return 0;
	}

	cpu_core_t *cpu = &cpu_core[curcpu];
	uint64_t pcs[7] = { 0, 0, 0, 0, 0, 0, UINT64_MAX };
	uint64_t fps[6] = { 0, 0, 0, 0, 0, UINT64_MAX };
	const uint64_t expected[] = { 0, 0x404040, 0x4040c0, 0x404100, 0, 0 };
	dtrace_getupcstack(pcs, 6);
	int ok = __builtin_memcmp(pcs, expected, sizeof(expected)) == 0 &&
	    pcs[6] == UINT64_MAX && dtrace_getustackdepth() == 3;

	cpu->cpuc_dtrace_flags = CPU_DTRACE_ENTRY;
	dtrace_getufpstack(pcs, fps, 6);
	const uint64_t entry_pcs[] = { 0, 0x404040, 0x404080, 0x4040c0, 0x404100, 0 };
	const uint64_t entry_fps[] = { 0, 0x400100, 0x400120, 0, 0 };
	ok = ok && __builtin_memcmp(pcs, entry_pcs, sizeof(entry_pcs)) == 0 &&
	    __builtin_memcmp(fps, entry_fps, sizeof(entry_fps)) == 0 &&
	    pcs[6] == UINT64_MAX && fps[5] == UINT64_MAX &&
	    dtrace_getustackdepth() == 4 && cpu->cpuc_dtrace_flags == CPU_DTRACE_ENTRY;
	raven_dtrace_probe_exit(cookie);

	const uint64_t missing = 0x401000;
	if (copyout(&missing, (void *)0x400100, sizeof(missing)) != 0 ||
	    !raven_dtrace_probe_enter(false, &cookie)) {
		raven_dtrace_cpu_fini();
		return 0;
	}
	cpu->cpuc_dtrace_flags = CPU_DTRACE_NOFAULT;
	cpu->cpuc_dtrace_illval = 42;
	dtrace_getupcstack(pcs, 6);
	ok = ok && cpu->cpuc_dtrace_flags == CPU_DTRACE_NOFAULT &&
	    cpu->cpuc_dtrace_illval == 42 && pcs[2] == 0x4040c0 && pcs[3] == 0;
	raven_dtrace_probe_exit(cookie);

	const uint64_t cycle = 0x400100;
	if (copyout(&cycle, (void *)0x400100, sizeof(cycle)) != 0 ||
	    !raven_dtrace_probe_enter(false, &cookie)) {
		raven_dtrace_cpu_fini();
		return 0;
	}
	cpu->cpuc_dtrace_flags = 0;
	dtrace_getupcstack(pcs, 6);
	ok = ok && cpu->cpuc_dtrace_flags == CPU_DTRACE_BADSTACK &&
	    cpu->cpuc_dtrace_illval == cycle && pcs[1] == 0x404040 && pcs[2] == 0;
	raven_dtrace_probe_exit(cookie);
	raven_dtrace_cpu_fini();
	return ok;
}

static uint32_t
last_cpu_slot(void)
{
	return MAXCPU - 1;
}

static int
check_dtrace_cpu(const struct raven_module_api_v1 *api)
{
	struct raven_module_api_v1 test_api = *api;
	test_api.size = offsetof(struct raven_module_api_v1, cpu_call);
	if (raven_dtrace_cpu_init(&test_api) != ENOTSUP)
		return 0;
	test_api.size = api->size;
	test_api.cpu_capacity--;
	if (raven_dtrace_cpu_init(&test_api) != ENOTSUP)
		return 0;
	test_api.cpu_capacity = api->cpu_capacity;
	test_api.current_cpu = last_cpu_slot;
	if (raven_dtrace_cpu_init(&test_api) != 0)
		return 0;
	processorid_t cpu = getcpuid();
	cpu_core[curcpu].cpuc_dtrace_illval = 42;
	int selected = cpu == MAXCPU - 1 &&
	    cpu_core[MAXCPU - 1].cpuc_dtrace_illval == 42 &&
	    cpu_core[0].cpuc_dtrace_illval == 0;
	raven_dtrace_cpu_fini();
	if (!selected || raven_dtrace_cpu_init(api) != 0)
		return 0;

	unsigned seen = 0;
	int cpu_index;
	CPU_FOREACH(cpu_index)
		seen |= 1U << cpu_index;
	int topology_ok = seen == 0xf && !CPU_ABSENT(0) && !CPU_ABSENT(3) &&
	    CPU_ABSENT(-1) && CPU_ABSENT(4) && mp_maxid == 3 && mp_ncpus == 4;
	if (!topology_ok) {
		raven_dtrace_cpu_fini();
		return 0;
	}
	cpu_core_t *core = &cpu_core[curcpu];
	core->cpuc_dtrace_illval = 42;
	if (raven_dtrace_dif_register(false, 0) != 0 ||
	    core->cpuc_dtrace_flags != CPU_DTRACE_BADADDR ||
	    core->cpuc_dtrace_illval != 0) {
		raven_dtrace_cpu_fini();
		return 0;
	}
	core->cpuc_dtrace_flags = 0;

	int ok = 0;
	kmutex_t state_lock;
	struct mtx unr_lock;
	mutex_init(&state_lock, "fixture state", MUTEX_DEFAULT, NULL);
	raven_dtrace_mtx_init(&unr_lock, "fixture ID arena");
	const void *state_owner;
	const void *arena_owner;
	if (raven_dtrace_lock_owner(&state_lock, &state_owner) != 0 ||
	    state_owner != NULL)
		goto done;
	if (getcpuid() != 0 || curcpu != 0 ||
	    MUTEX_HELD(&cpu_lock) || MUTEX_HELD(&state_lock) || mtx_owned(&unr_lock) ||
	    (uintptr_t)cpu_core % 64 != 0 || (uintptr_t)solaris_cpu % 64 != 0 ||
	    sizeof(cpu_core[0]) % 64 != 0 || sizeof(solaris_cpu[0]) % 64 != 0)
		goto done;

	mutex_enter(&cpu_lock);
	mutex_enter(&state_lock);
	mtx_lock(&unr_lock);
	cpu_core[curcpu].cpuc_dtrace_flags = CPU_DTRACE_NOFAULT;
	cpu_core[curcpu].cpuc_dtrace_illval = 42;
	solaris_cpu[curcpu].cpu_dtrace_chilled = 19;
	ok = MUTEX_HELD(&cpu_lock) && MUTEX_HELD(&state_lock) &&
	    mtx_owned(&unr_lock) &&
	    raven_dtrace_lock_owner(&state_lock, &state_owner) == 0 &&
	    raven_dtrace_lock_owner(&unr_lock.native, &arena_owner) == 0 &&
	    state_owner != NULL && state_owner == arena_owner &&
	    state_owner == raven_dtrace_current_thread() &&
	    cpu_core[0].cpuc_dtrace_flags == CPU_DTRACE_NOFAULT &&
	    cpu_core[0].cpuc_dtrace_illval == 42 &&
	    solaris_cpu[0].cpu_dtrace_chilled == 19 &&
	    solaris_cpu[MAXCPU - 1].cpuid == MAXCPU - 1 &&
	    cpu_core[MAXCPU - 1].cpuc_dtrace_illval == 0 &&
	    cpu_core[1].cpuc_dtrace_flags == 0 &&
	    cpu_core[1].cpuc_dtrace_illval == 0 &&
	    solaris_cpu[1].cpu_dtrace_chilled == 0;
	mtx_unlock(&unr_lock);
	ok = ok && !mtx_owned(&unr_lock) && MUTEX_HELD(&state_lock);
	mutex_exit(&state_lock);
	ok = ok && MUTEX_HELD(&cpu_lock) && !MUTEX_HELD(&state_lock);
	ok = ok && raven_dtrace_lock_owner(&state_lock, &state_owner) == 0 &&
	    state_owner == NULL;
	mutex_exit(&cpu_lock);
	ok = ok && !MUTEX_HELD(&cpu_lock);
done:
	mtx_destroy(&unr_lock);
	mutex_destroy(&state_lock);
	raven_dtrace_cpu_fini();
	return ok;
}

int32_t
raven_module_init(const struct raven_module_api_v1 *api)
{
	if (api->version != RAVEN_MODULE_ABI_V1 || api->size < sizeof(*api))
		return 1;
	if (api->online_cpus() != 4)
		return 25;
	if (!check_engine_lifecycle(api))
		return 26;
	struct raven_module_api_v1 old = *api;
	old.size = offsetof(struct raven_module_api_v1, copy_from_user);
	if (raven_dtrace_bind_usercopy(&old) != ENOTSUP ||
	    raven_dtrace_bind_usercopy(api) != 0)
		return 14;
	uint64_t start = api->monotonic_ns();
	uint64_t elapsed = 0;
	if (start == 0)
		return 6;
	for (unsigned i = 0; i < 1000000; i++) {
		uint64_t now = api->monotonic_ns();
		if (now < start)
			return 7;
		elapsed = now - start;
		if (elapsed >= 100000)
			break;
	}
	if (elapsed < 100000)
		return 8;
	/* Both qtests start QEMU's RTC at 2025-01-02 03:04:05 UTC. */
	uint64_t realtime = api->realtime_ns();
	if (realtime < UINT64_C(1735787045000000000) ||
	    realtime >= UINT64_C(1735787105000000000))
		return 12;
	if (initialized != 0x726176656e || uninitialized != 0)
		return 2;
	if (!check_dtrace_rand())
		return 9;
	if (!check_dtrace_atomics())
		return 10;
	if (!check_freestanding_imports())
		return 11;
	char copied[8];
	char joined[5] = "Ra";
	if (strcpy(copied, "Raven") != copied || strlen(copied) != 5 ||
	    strcmp(copied, "Raven") != 0 || strncmp(copied, "Ravel", 4) != 0 ||
	    memchr(copied, 'v', 5) != copied + 2 ||
	    strncpy(copied, "BSD", sizeof (copied)) != copied ||
	    __builtin_memcmp(copied, "BSD\0\0\0\0", sizeof (copied)) != 0 ||
	    strlcat(joined, "venBSD", sizeof (joined)) != 8 ||
	    __builtin_memcmp(joined, "Rave", sizeof (joined)) != 0)
		return 27;
	if (!check_dtrace_cdev())
		return 13;
	if (!check_dtrace_cpu(api))
		return 15;
	if (!check_dtrace_kmem(api))
		return 16;
	if (!check_dtrace_modctl())
		return 17;
	if (!check_probe_character_classes())
		return 22;
	char formatted[12];
	if (snprintf(formatted, sizeof (formatted), "%s %zu", "Raven", (size_t)42) != 8 ||
	    __builtin_memcmp(formatted, "Raven 42", 9) != 0 ||
	    snprintf(formatted, 5, "%jd", (intmax_t)INT64_MIN) != 20 ||
	    __builtin_memcmp(formatted, "-922", 5) != 0 ||
	    snprintf(NULL, 0, "%08x", 31U) != 8)
		return 20;
	old.size = offsetof(struct raven_module_api_v1, diagnostic);
	if (raven_dtrace_diagnostic_bind(&old) != ENOTSUP ||
	    raven_dtrace_diagnostic_bind(api) != 0)
		return 20;
	cmn_err(CE_WARN, "dtrace fixture: %s %zu", "Raven", (size_t)42);
	if (!check_optional_debugger(api))
		return 23;
	if (RAVEN_DTRACE_GLOBAL_JAIL_ID != 0 ||
	    __builtin_memcmp(RAVEN_DTRACE_GLOBAL_JAIL_NAME, "0", sizeof ("0")) != 0)
		return 24;
	old.size = offsetof(struct raven_module_api_v1, current_credentials);
	if (CRED() != NULL || raven_dtrace_cred_init(&old) != ENOTSUP ||
	    raven_dtrace_cred_init(api) != 0)
		return 18;
	cred_t *cred = CRED();
	if (!raven_dtrace_cred_is_root(cred) || raven_dtrace_cred_is_root(NULL))
		return 18;
	cred_t consumer = { .cr_uid = 101, .cr_gid = 202 };
	cred_t owner = { .cr_uid = 101, .cr_ruid = 101, .cr_svuid = 101,
	    .cr_gid = 202, .cr_rgid = 202, .cr_svgid = 202 };
	if (!raven_dtrace_cred_owns(&consumer, &owner) ||
	    raven_dtrace_cred_owns(&consumer, NULL))
		return 32;
	owner.cr_svuid = 0;
	if (raven_dtrace_cred_owns(&consumer, &owner))
		return 32;
	owner.cr_svuid = 101;
	owner.cr_rgid = 0;
	if (raven_dtrace_cred_owns(&consumer, &owner))
		return 32;
	struct raven_module_thread_ids thread_ids;
	struct raven_module_thread_ids repeated;
	if (api->current_thread_ids(NULL) != EINVAL ||
	    raven_dtrace_thread_ids(&thread_ids) != 0 ||
	    api->current_thread_ids(&repeated) != 0 ||
	    thread_ids.pid != 0 || thread_ids.ppid != 0 || thread_ids.tid == 0 ||
	    __builtin_memcmp(&thread_ids, &repeated, sizeof (thread_ids)) != 0)
		return 28;
	struct raven_dtrace_hex property;
	uint8_t bytes[7] = { 0 };
	if (raven_dtrace_preload_bind(api) != 0 ||
	    raven_dtrace_dof_hex("dof-data-0", &property) != 0 ||
	    property.bytes != 6 ||
	    raven_dtrace_hex_decode(&property, bytes, 6) != 0 ||
	    __builtin_memcmp(bytes, "\x7f" "DOF\xa5\x02", sizeof (bytes)) != 0 ||
	    raven_dtrace_hex_decode(&property, bytes, 7) != EINVAL ||
	    raven_dtrace_dof_hex("dof-data-1", &property) != EINVAL ||
	    raven_dtrace_dof_hex("dof-data-2", &property) != EINVAL ||
	    raven_dtrace_dof_hex("dof-data-3", &property) != ENOENT)
		return 29;
	uint64_t seed[2] = { 0 };
	uint64_t next_seed[2] = { 0 };
	if (raven_dtrace_random_bind(api) != 0 ||
	    raven_dtrace_random_seed(seed) != 0 ||
	    (seed[0] | seed[1]) == 0 ||
	    raven_dtrace_random_seed(next_seed) != 0 ||
	    __builtin_memcmp(seed, next_seed, sizeof (seed)) == 0)
		return 30;
	uint64_t managed_bytes = api->managed_memory_bytes();
	const uint64_t limit = raven_dtrace_buffer_limit(128);
	const uint64_t invalid_limit = raven_dtrace_buffer_limit(0);
	if (managed_bytes < (UINT64_C(32) << 20) ||
	    limit != managed_bytes / (128 * 4) ||
	    invalid_limit != 0)
		return 31;
	if (api->allocate(1, 24) != NULL)
		return 3;
	scratch = api->allocate(sizeof (*scratch), 64);
	if (scratch == NULL)
		return 4;
	if ((uintptr_t)scratch % 64 != 0 || *scratch != 0) {
		api->release(scratch, sizeof (*scratch), 64);
		return 5;
	}
	kernel = api;
	old.size = offsetof(struct raven_module_api_v1, timer_hz);
	if (raven_dtrace_callout_bind(&old) != ENOTSUP ||
	    raven_dtrace_callout_bind(api) != 0 ||
	    hz != api->timer_hz) {
		api->release(scratch, sizeof (*scratch), 64);
		return 19;
	}
	callout_init(&cleaner, 1);
	callout_init(&cancelled, 1);
	callout_reset(&cancelled, 1, fixture_cancelled, &cancelled_fires);
	callout_drain(&cancelled);
	callout_reset(&cleaner, 60000, fixture_clean, &callout_fires);
	if (callout_reset(&cleaner, 1, fixture_clean, &callout_fires) != 1) {
		callout_drain(&cleaner);
		api->release(scratch, sizeof (*scratch), 64);
		return 19;
	}
	opener = raven_dtrace_cred_clone(cred);
	old.size = offsetof(struct raven_module_api_v1, taskq_init);
	if (raven_dtrace_taskq_bind(&old) != ENOTSUP || raven_dtrace_taskq_bind(api) != 0)
		goto taskq_error;
	fixture_tasks = taskq_create("fixture tasks", 1, 0, 0, 0, 0);
	if (fixture_tasks == NULL)
		goto taskq_error;
	old.size = offsetof(struct raven_module_api_v1, module_watch);
	if (raven_dtrace_event_bind(&old) != ENOTSUP || raven_dtrace_event_bind(api) != 0 ||
	    raven_dtrace_event_watch(fixture_loaded, fixture_unload_try) != 0)
		goto taskq_error;
	if (api->process_watch(fixture_process_change) != 0)
		goto taskq_error;
	first_task_id = taskq_dispatch(fixture_tasks, fixture_task, (void *)&first_task, TQ_SLEEP);
	second_task_id = taskq_dispatch(fixture_tasks, fixture_task, (void *)&second_task, TQ_SLEEP);
	*scratch = initialized;
	uninitialized = initialized + 1;
	return 0;

taskq_error:
	taskq_destroy(fixture_tasks);
	callout_drain(&cleaner);
	raven_dtrace_cred_free(opener);
	api->release(scratch, sizeof (*scratch), 64);
	return 21;
}

int32_t
raven_module_fini(void)
{
	raven_dtrace_event_unwatch();
	kernel->process_unwatch();
	if (process_forks != 2 || process_retires != 3 || process_callback_error != 0)
		return 36;
	if (loaded_file == NULL || unload_attempts != 2)
		return 10;
	taskq_destroy(fixture_tasks);
	if (!cross_call_ok)
		return 11;
	if (first_task_id == 0 || second_task_id == 0 || first_task_id == second_task_id ||
	    task_state != 2 || task_order_error != 0)
		return 9;
	callout_drain(&cleaner);
	if (callout_fires != 2 || cancelled_fires != 0)
		return 8;
	if (uninitialized != 0x726176656f || *scratch != initialized)
		return 1;
	int error = check_dtrace_usercopy();
	if (error != 0)
		return error;
	if (!check_probe_usercopy())
		return 38;
	if (!check_probe_kernel_read())
		return 41;
	if (!check_dif_user_stack())
		return 39;
	if (!check_dif_registers())
		return 33;
	if (!check_probe_arguments())
		return 40;
	if (!check_dif_kernel_stack())
		return 37;
	if (!check_dif_vtime())
		return 34;
	if (!check_dif_process_context())
		return 35;
	/* The boot selftest changed all but the real UID before calling fini. */
	cred_t *cred = CRED();
	if (cred == NULL || raven_dtrace_cred_is_root(cred) ||
	    crgetuid(cred) != 1001 || crgetruid(cred) != 0 || cred->cr_svuid != 1002 ||
	    crgetgid(cred) != 1004 || cred->cr_rgid != 1003 || cred->cr_svgid != 1005 ||
	    !raven_dtrace_cred_is_root(opener) || crgetgid(opener) != 0)
		return 7;
	raven_dtrace_cred_free(opener);
	kernel->release(scratch, sizeof (*scratch), 64);
	return 0;
}
