/* SPDX-License-Identifier: CDDL-1.0 */
/*
 * CDDL HEADER START
 *
 * The contents of this file are subject to the terms of the
 * Common Development and Distribution License (the "License").
 * You may not use this file except in compliance with the License.
 *
 * You can obtain a copy of the license at
 * addons/dtrace/freebsd/cddl/contrib/opensolaris/OPENSOLARIS.LICENSE.
 * See the License for the specific language governing permissions
 * and limitations under the License.
 *
 * When distributing Covered Code, include this CDDL HEADER in each
 * file and include the License file at usr/src/OPENSOLARIS.LICENSE.
 * If applicable, add the following below this CDDL HEADER, with the
 * fields enclosed by brackets "[]" replaced with your own identifying
 * information: Portions Copyright [yyyy] [name of copyright owner]
 *
 * CDDL HEADER END
 *
 * The AMD64 legacy register mapping comes from FreeBSD's dtrace_getreg().
 * Copyright 2005 Sun Microsystems, Inc. All rights reserved.
 * Portions Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors.
 */

#include <bits/errno.h>
#include <sys/cpuvar.h>
#include "regset.h"

uint64_t
raven_dtrace_dif_register(bool user, uint64_t reg)
{
	uint64_t index = reg;
#if defined(__x86_64__)
	/* Preserve the legacy ABI indices used by the pinned reg.d. */
	static const uint8_t regmap[] = {
		REG_GS, REG_FS, REG_ES, REG_DS, REG_RDI, REG_RSI,
		REG_RBP, REG_RSP, REG_RBX, REG_RDX, REG_RCX, REG_RAX,
		REG_TRAPNO, REG_ERR, REG_RIP, REG_CS, REG_RFL, REG_RSP,
		REG_SS,
	};
	if (reg <= GS)
		index = regmap[reg];
	else
		index = reg - (GS + 1);
#endif

	uint64_t value;
	int error = raven_dtrace_read_register(user,
	    index < UINT32_MAX ? (uint32_t)index : UINT32_MAX, &value);
	if (error == 0)
		return value;

	cpu_core_t *cpu = &cpu_core[curcpu];
	if (error == ENOENT) {
		cpu->cpuc_dtrace_flags |= CPU_DTRACE_BADADDR;
		cpu->cpuc_dtrace_illval = 0;
	} else {
		cpu->cpuc_dtrace_flags |= CPU_DTRACE_ILLOP;
	}
	return 0;
}
