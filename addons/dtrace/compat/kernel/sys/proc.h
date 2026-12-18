/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_PROC_H
#define RAVEN_DTRACE_SYS_PROC_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Preserve the process and thread pointer types in the pinned DTrace
 * declarations without exposing the Rust scheduler's object layouts. */
typedef struct proc proc_t;
typedef struct thread kthread_t;
struct trapframe;

struct raven_module_thread_ids;
struct raven_module_process_identity;
int raven_dtrace_thread_ids(struct raven_module_thread_ids *);
kthread_t *raven_dtrace_current_thread(void);
int raven_dtrace_copy_exec(bool, uint8_t *, size_t, size_t *);
uint32_t raven_dtrace_errno(void);
int raven_dtrace_progeny_of(int32_t, bool *);
uint64_t raven_dtrace_thread_sequence(void);
int raven_dtrace_post_signal(uint64_t);
int raven_dtrace_process_identity(struct raven_module_process_identity *);
int raven_dtrace_helper_owner(int32_t, proc_t **);
proc_t *raven_dtrace_current_process(void);
void *raven_dtrace_helpers(const proc_t *);
void raven_dtrace_set_helpers(const proc_t *, void *);
uint64_t raven_dtrace_process_pid(const proc_t *);
int raven_dtrace_process_watch(void (*)(const void *, const void *));
void raven_dtrace_process_unwatch(void);

#endif
