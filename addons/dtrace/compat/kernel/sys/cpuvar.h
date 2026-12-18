/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_CPUVAR_H
#define RAVEN_DTRACE_SYS_CPUVAR_H

#include <sys/cpuvar_defs.h>
#include <sys/mutex.h>

/* Also used by the pinned engine's fixed-size arrays. Checked at init. */
#define MAXCPU 64
#define CPU_CACHE_COHERENCE_SIZE 64

typedef struct cpu_core {
	_Alignas(CPU_CACHE_COHERENCE_SIZE) uint16_t cpuc_dtrace_flags;
	uintptr_t cpuc_dtrace_illval;
} cpu_core_t;

typedef struct {
	_Alignas(CPU_CACHE_COHERENCE_SIZE) int cpuid;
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

/* The probe or trap entry must prevent migration while using a CPU slot. */
int raven_dtrace_current_cpu(void);
#define curcpu (raven_dtrace_current_cpu())

#endif
