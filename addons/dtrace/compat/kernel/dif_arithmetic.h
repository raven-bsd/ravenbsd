/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_DIF_ARITHMETIC_H
#define RAVEN_DTRACE_DIF_ARITHMETIC_H

#include <stdint.h>

/* An alignment is a nonzero power of two. Use the full address width even
 * when callers pass a narrow alignment, such as a DOF record field. */
#define IS_P2ALIGNED(value, alignment) \
	(((uintptr_t)(value) & ((uintptr_t)(alignment) - 1)) == 0)
#define P2ROUNDUP(value, alignment) \
	(((uintptr_t)(value) + ((uintptr_t)(alignment) - 1)) & \
	~((uintptr_t)(alignment) - 1))
#define P2PHASEUP(value, alignment, phase) \
	(P2ROUNDUP((uintptr_t)(value) - (uintptr_t)(phase), alignment) + \
	(uintptr_t)(phase))

/* The donor's DOF predicate accepts zero for an unspecified alignment. */
#define ISP2(value) (((value) & ((value) - 1)) == 0)

/* Use the engine's active assertion policy, including its probe-safe path. */
#define ASSERT3U(left, op, right) ASSERT((uint64_t)(left) op (uint64_t)(right))

#endif
