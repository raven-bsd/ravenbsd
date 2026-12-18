/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_CPUVAR_H
#define RAVEN_DTRACE_SYS_CPUVAR_H

#include <stdbool.h>
#include <sys/cpuvar_defs.h>
#include <sys/mutex.h>
#include <sys/processor.h>

/* Also used by the pinned engine's fixed-size arrays. Checked at init. */
#define MAXCPU 64
#define CPU_CACHE_COHERENCE_SIZE 64

struct raven_module_syscall_event;

typedef struct cpu_core {
	_Alignas(CPU_CACHE_COHERENCE_SIZE) uint16_t cpuc_dtrace_flags;
	uint16_t cpuc_dtrace_depth;
	uintptr_t cpuc_dtrace_illval;
	uintptr_t cpuc_dtrace_error_value;
	const struct raven_module_syscall_event *cpuc_dtrace_syscall;
} cpu_core_t;

typedef struct {
	_Alignas(CPU_CACHE_COHERENCE_SIZE) processorid_t cpuid;
	uint32_t cpu_intr_actv;
	uintptr_t cpu_dtrace_caller;
	int64_t cpu_dtrace_chillmark;
	int64_t cpu_dtrace_chilled;
} solaris_cpu_t;

typedef solaris_cpu_t cpu_t;

typedef enum {
	CPU_CONFIG = 1,
	CPU_UNCONFIG = 2,
} cpu_setup_t;

/* Module-local definitions: references from other objects need no GOT. */
extern cpu_core_t cpu_core[MAXCPU] __attribute__((visibility("hidden")));
extern solaris_cpu_t solaris_cpu[MAXCPU] __attribute__((visibility("hidden")));
extern kmutex_t cpu_lock __attribute__((visibility("hidden")));

/* Bind before engine setup, unbind only after users and probes quiesce. */
int raven_dtrace_cpu_init(const struct raven_module_api_v1 *);
void raven_dtrace_cpu_fini(void);

uintptr_t dtrace_interrupt_disable(void);
void dtrace_interrupt_enable(uintptr_t);
bool raven_dtrace_probe_enter(bool, uintptr_t *);
void raven_dtrace_probe_exit(uintptr_t);
int raven_dtrace_read_register(bool, uint32_t, uint64_t *);
uint64_t raven_dtrace_dif_register(bool, uint64_t);
bool raven_dtrace_vtime_supported(void);
uint64_t raven_dtrace_vtime_ns(void);
void raven_dtrace_vtime_pause(void);
void raven_dtrace_vtime_resume(void);

#define curcpu (getcpuid())

#endif
