/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the perf_event_attr record the
 * sanitizer runtime compiles against. The leading fields are the published
 * Linux ABI; the reserved tail keeps the full record size. Only the type and
 * size offsets are part of the compiler-rt layout check.
 */
#ifndef _LINUX_PERF_EVENT_H
#define _LINUX_PERF_EVENT_H

#include <asm/types.h>

struct perf_event_attr {
	__u32 type;
	__u32 size;
	__u64 config;
	__u64 sample_period;
	__u64 sample_type;
	__u64 read_format;
	__u64 disabled_flags;
	__u64 wakeup;
	__u64 bp_type;
	__u64 config1;
	__u64 config2;
	__u64 branch_sample_type;
	__u64 sample_regs_user;
	__u64 sample_stack_user;
	__u64 reserved[4];
};

#endif /* _LINUX_PERF_EVENT_H */
