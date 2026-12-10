/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: the published Linux uapi perf_event ABI. The record layout,
 * event-type, counter and ioctl values are ABI facts from
 * linux/include/uapi/linux/perf_event.h (GPL-2.0 with the Linux-syscall-note,
 * read-only reference; this declaration is written for RavenBSD).
 */
#ifndef _LINUX_PERF_EVENT_H
#define _LINUX_PERF_EVENT_H

#include <asm/types.h>
#include <sys/ioctl.h>

/* Event types. */
#define PERF_TYPE_HARDWARE		0
#define PERF_TYPE_SOFTWARE		1
#define PERF_TYPE_TRACEPOINT		2
#define PERF_TYPE_HW_CACHE		3
#define PERF_TYPE_RAW			4
#define PERF_TYPE_BREAKPOINT		5

#define PERF_TYPE_MAX			6

/* read_format bits. */
#define PERF_FORMAT_TOTAL_TIME_ENABLED	(1ULL << 0)
#define PERF_FORMAT_TOTAL_TIME_RUNNING	(1ULL << 1)
#define PERF_FORMAT_ID			(1ULL << 2)
#define PERF_FORMAT_GROUP		(1ULL << 3)
#define PERF_FORMAT_LOST		(1ULL << 4)

/* Hardware counters. */
#define PERF_COUNT_HW_CPU_CYCLES		0
#define PERF_COUNT_HW_INSTRUCTIONS		1
#define PERF_COUNT_HW_CACHE_REFERENCES		2
#define PERF_COUNT_HW_CACHE_MISSES		3
#define PERF_COUNT_HW_BRANCH_INSTRUCTIONS	4
#define PERF_COUNT_HW_BRANCH_MISSES		5
#define PERF_COUNT_HW_BUS_CYCLES		6
#define PERF_COUNT_HW_STALLED_CYCLES_FRONTEND	7
#define PERF_COUNT_HW_STALLED_CYCLES_BACKEND	8
#define PERF_COUNT_HW_REF_CPU_CYCLES		9

/* Software counters. */
#define PERF_COUNT_SW_CPU_CLOCK			0
#define PERF_COUNT_SW_TASK_CLOCK		1
#define PERF_COUNT_SW_PAGE_FAULTS		2
#define PERF_COUNT_SW_CONTEXT_SWITCHES		3
#define PERF_COUNT_SW_CPU_MIGRATIONS		4
#define PERF_COUNT_SW_PAGE_FAULTS_MIN		5
#define PERF_COUNT_SW_PAGE_FAULTS_MAJ		6
#define PERF_COUNT_SW_ALIGNMENT_FAULTS		7
#define PERF_COUNT_SW_EMULATION_FAULTS		8
#define PERF_COUNT_SW_DUMMY			9
#define PERF_COUNT_SW_BPF_OUTPUT		10
#define PERF_COUNT_SW_CGROUP_SWITCHES		11

/* Hardware cache identities, operations and results. */
#define PERF_COUNT_HW_CACHE_L1D			0
#define PERF_COUNT_HW_CACHE_L1I			1
#define PERF_COUNT_HW_CACHE_LL			2
#define PERF_COUNT_HW_CACHE_DTLB		3
#define PERF_COUNT_HW_CACHE_ITLB		4
#define PERF_COUNT_HW_CACHE_BPU			5
#define PERF_COUNT_HW_CACHE_NODE		6

#define PERF_COUNT_HW_CACHE_OP_READ		0
#define PERF_COUNT_HW_CACHE_OP_WRITE		1
#define PERF_COUNT_HW_CACHE_OP_PREFETCH		2
#define PERF_COUNT_HW_CACHE_OP_PREFETCHW	3

#define PERF_COUNT_HW_CACHE_RESULT_ACCESS	0
#define PERF_COUNT_HW_CACHE_RESULT_MISS		1

struct perf_event_attr {
	__u32 type;
	__u32 size;
	__u64 config;
	__u64 sample_period;
	__u64 sample_type;
	__u64 read_format;
	__u64 disabled : 1,
	      inherit : 1,
	      pinned : 1,
	      exclusive : 1,
	      exclude_user : 1,
	      exclude_kernel : 1,
	      exclude_hv : 1,
	      exclude_idle : 1,
	      mmap : 1,
	      comm : 1,
	      freq : 1,
	      inherit_stat : 1,
	      enable_on_exec : 1,
	      task : 1,
	      watermark : 1,
	      precise_ip : 2,
	      mmap_data : 1,
	      sample_id_all : 1,
	      exclude_host : 1,
	      exclude_guest : 1,
	      exclude_callchain_kernel : 1,
	      exclude_callchain_user : 1,
	      mmap2 : 1,
	      comm_exec : 1,
	      use_clockid : 1,
	      context_switch : 1,
	      write_backward : 1,
	      namespaces : 1,
	      ksymbol : 1,
	      bpf_event : 1,
	      aux_output : 1,
	      cgroup : 1,
	      text_poke : 1,
	      build_id : 1,
	      inherit_thread : 1,
	      remove_on_exec : 1,
	      sigtrap : 1,
	      __reserved_1 : 26;
	__u32 wakeup_events;
	__u32 bp_type;
	__u64 config1;
	__u64 config2;
	__u64 branch_sample_type;
	__u64 sample_regs_user;
	__u32 sample_stack_user;
	__s32 clockid;
	__u64 sample_regs_intr;
	__u32 aux_watermark;
	__u16 sample_max_stack;
	__u16 __reserved_2;
	__u32 aux_sample_size;
	__u32 __reserved_3;
	__u64 sig_data;
};

/* ioctls. */
#define PERF_EVENT_IOC_ENABLE		_IO('$', 0)
#define PERF_EVENT_IOC_DISABLE		_IO('$', 1)
#define PERF_EVENT_IOC_REFRESH		_IO('$', 2)
#define PERF_EVENT_IOC_RESET		_IO('$', 3)
#define PERF_EVENT_IOC_PERIOD		_IOW('$', 4, __u64)
#define PERF_EVENT_IOC_SET_OUTPUT	_IO('$', 5)
#define PERF_EVENT_IOC_SET_FILTER	_IOW('$', 6, char *)
#define PERF_EVENT_IOC_ID		_IOR('$', 7, __u64)
#define PERF_EVENT_IOC_SET_BPF		_IOW('$', 8, __u32)
#define PERF_EVENT_IOC_PAUSE_OUTPUT	_IOW('$', 9, __u32)
#define PERF_EVENT_IOC_MODIFY_ATTRIBUTES _IOW('$', 11, __u32)

#define PERF_IOC_FLAG_GROUP		(1U << 0)

#endif /* _LINUX_PERF_EVENT_H */
