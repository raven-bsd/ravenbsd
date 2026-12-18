/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <raven_module.h>
#include <sys/cpuvar.h>
#include <sys/proc.h>
#include "probe_usercopy.h"
#include "regset.h"
#include "user_stack.h"

#define MAX_USER_FRAMES 2048

#if defined(__aarch64__)
#define USER_PC REG_PC
#define USER_FP REG_FP
#else
#define USER_PC REG_RIP
#define USER_FP REG_RBP
#endif

struct user_frame {
	uint64_t predecessor;
	uint64_t return_pc;
};

static bool
read_stack(cpu_core_t *cpu, uint64_t address, void *target, size_t size)
{
	uint16_t flags = cpu->cpuc_dtrace_flags;
	uintptr_t illval = cpu->cpuc_dtrace_illval;
	dtrace_copyin(address, (uintptr_t)target, size, &cpu->cpuc_dtrace_flags);
	if ((cpu->cpuc_dtrace_flags & CPU_DTRACE_FAULT) == 0)
		return true;
	/* Keep frames already captured when the rest of the user stack is absent. */
	cpu->cpuc_dtrace_flags = flags;
	cpu->cpuc_dtrace_illval = illval;
	return false;
}

static bool
entry_caller(cpu_core_t *cpu, uint64_t *pc)
{
#if defined(__aarch64__)
	(void)cpu;
	return raven_dtrace_read_register(true, REG_LR, pc) == 0;
#else
	uint64_t sp;
	return raven_dtrace_read_register(true, REG_RSP, &sp) == 0 &&
	    read_stack(cpu, sp, pc, sizeof(*pc));
#endif
}

static size_t
walk_user_stack(cpu_core_t *cpu, uint64_t pc, uint64_t fp, uint64_t *pcs,
    uint64_t *fps, size_t limit)
{
	size_t count = 0;
	if (limit == 0 || pc == 0)
		return 0;
	if ((cpu->cpuc_dtrace_flags & CPU_DTRACE_ENTRY) != 0) {
		if (pcs != NULL)
			pcs[count] = pc;
		if (fps != NULL)
			fps[count] = 0;
		count++;
		if (count == limit || !entry_caller(cpu, &pc))
			return count;
	}

	while (pc != 0 && count < limit) {
		if (count == MAX_USER_FRAMES) {
			cpu->cpuc_dtrace_flags |= CPU_DTRACE_BADSTACK;
			cpu->cpuc_dtrace_illval = fp;
			break;
		}
		if (pcs != NULL)
			pcs[count] = pc;
		if (fps != NULL)
			fps[count] = fp;
		count++;
		if (count == limit || fp == 0)
			break;
		struct user_frame frame;
		if (fp % sizeof(uint64_t) != 0) {
			cpu->cpuc_dtrace_flags |= CPU_DTRACE_BADSTACK;
			cpu->cpuc_dtrace_illval = fp;
			break;
		}
		if (!read_stack(cpu, fp, &frame, sizeof(frame)))
			break;
		if (frame.predecessor != 0 && frame.predecessor <= fp) {
			cpu->cpuc_dtrace_flags |= CPU_DTRACE_BADSTACK;
			cpu->cpuc_dtrace_illval = frame.predecessor;
			break;
		}
		pc = frame.return_pc;
		fp = frame.predecessor;
	}
	return count;
}

void
dtrace_getufpstack(uint64_t *pcs, uint64_t *fps, int limit)
{
	cpu_core_t *cpu = &cpu_core[curcpu];
	if (limit <= 0 || (cpu->cpuc_dtrace_flags & CPU_DTRACE_FAULT) != 0)
		return;

	struct raven_module_process_identity identity;
	uint64_t pc, fp;
	size_t capacity = (size_t)limit - 1;
	size_t count = 0;
	pcs[0] = 0;
	if (raven_dtrace_read_register(true, USER_PC, &pc) == 0 &&
	    raven_dtrace_read_register(true, USER_FP, &fp) == 0 &&
	    raven_dtrace_process_identity(&identity) == 0) {
		pcs[0] = identity.pid;
		count = walk_user_stack(cpu, pc, fp, pcs + 1, fps, capacity);
	}
	for (size_t i = count; i < capacity; i++) {
		pcs[i + 1] = 0;
		if (fps != NULL)
			fps[i] = 0;
	}
}

void
dtrace_getupcstack(uint64_t *pcs, int limit)
{
	dtrace_getufpstack(pcs, NULL, limit);
}

int
dtrace_getustackdepth(void)
{
	cpu_core_t *cpu = &cpu_core[curcpu];
	uint64_t pc, fp;
	if (raven_dtrace_read_register(true, USER_PC, &pc) != 0 ||
	    raven_dtrace_read_register(true, USER_FP, &fp) != 0)
		return 0;
	if ((cpu->cpuc_dtrace_flags & CPU_DTRACE_FAULT) != 0)
		return -1;
	return (int)walk_user_stack(cpu, pc, fp, NULL, NULL, MAX_USER_FRAMES + 1);
}
