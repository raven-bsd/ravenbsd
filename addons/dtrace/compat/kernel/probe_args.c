/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <sys/cpuvar.h>
#include "kernel_stack.h"
#include "probe_args.h"
#include "regset.h"

extern uint32_t dtrace_probeid_error __attribute__((visibility("hidden")));
void dtrace_probe(uint32_t, uintptr_t, uintptr_t, uintptr_t, uintptr_t, uintptr_t);

uint64_t
dtrace_getarg(int arg, int aframes)
{
#if defined(__aarch64__)
	static const uint8_t registers[] = {
		REG_X0, REG_X1, REG_X2, REG_X3, REG_X4, REG_X5, REG_X6, REG_X7
	};
	const uint32_t stackreg = REG_SP;
	const uint64_t return_words = 0;
#else
	static const uint8_t registers[] = {
		REG_RDI, REG_RSI, REG_RDX, REG_RCX, REG_R8, REG_R9
	};
	const uint32_t stackreg = REG_RSP;
	const uint64_t return_words = 1;
#endif
	(void)aframes;
	cpu_core_t *cpu = &cpu_core[curcpu];
	if (arg < 0) {
		cpu->cpuc_dtrace_flags |= CPU_DTRACE_ILLOP;
		return 0;
	}

	uint64_t value;
	if ((unsigned int)arg < sizeof(registers)) {
		if (raven_dtrace_read_register(false, registers[arg], &value) == 0)
			return value;
		cpu->cpuc_dtrace_flags |= CPU_DTRACE_ILLOP;
		return 0;
	}

	uint64_t sp;
	if (raven_dtrace_read_register(false, stackreg, &sp) != 0) {
		cpu->cpuc_dtrace_flags |= CPU_DTRACE_ILLOP;
		return 0;
	}
	uint64_t displacement = ((uint64_t)arg - sizeof(registers) + return_words) *
	    sizeof(uint64_t);
	if (displacement > UINT64_MAX - sp) {
		cpu->cpuc_dtrace_illval = sp;
		cpu->cpuc_dtrace_flags |= CPU_DTRACE_BADADDR;
		return 0;
	}
	uint64_t address = sp + displacement;
	if (address % sizeof(uint64_t) != 0) {
		cpu->cpuc_dtrace_illval = address;
		cpu->cpuc_dtrace_flags |= CPU_DTRACE_BADALIGN;
		return 0;
	}
	if (raven_dtrace_kernel_stack_word(address, &value) == 0)
		return value;
	cpu->cpuc_dtrace_illval = address;
	cpu->cpuc_dtrace_flags |= CPU_DTRACE_BADADDR;
	return 0;
}

void
dtrace_probe_error(struct dtrace_state *state, uint32_t epid, int which,
    int fault, int offset, uintptr_t illval)
{
	uintptr_t cookie = dtrace_interrupt_disable();
	cpu_core_t *cpu = &cpu_core[curcpu];
	uintptr_t previous = cpu->cpuc_dtrace_error_value;
	cpu->cpuc_dtrace_error_value = illval;
	dtrace_probe(dtrace_probeid_error, (uintptr_t)state, epid, (uintptr_t)which,
	    (uintptr_t)fault, (uintptr_t)offset);
	cpu->cpuc_dtrace_error_value = previous;
	dtrace_interrupt_enable(cookie);
}
