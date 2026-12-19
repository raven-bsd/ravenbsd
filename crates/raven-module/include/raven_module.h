/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_MODULE_H
#define RAVEN_MODULE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define RAVEN_MODULE_ABI_V1 1

/* Opaque storage for a kernel mutex, initialized by mutex_init. Its address
 * must stay stable until mutex_destroy, and destroy requires quiescence. */
struct raven_module_mutex {
	_Alignas(uint64_t) unsigned char storage[sizeof(uint64_t)];
};

/* Stable, opaque deferred timer storage. Drain before reclaiming it. */
struct raven_module_callout {
	_Alignas(uint64_t) unsigned char storage[6 * sizeof(uint64_t)];
};

typedef void raven_module_callout_fn(void *);
typedef void raven_module_task_fn(void *);
typedef void raven_module_cpu_fn(void *);

/* Stable, opaque deferred task queue storage. Destroy before reclaiming it. */
struct raven_module_taskq {
	_Alignas(uint64_t) unsigned char storage[2 * sizeof(uint64_t)];
};

enum raven_module_diagnostic_level {
	RAVEN_MODULE_LOG_INFO = 1,
	RAVEN_MODULE_LOG_WARNING = 2,
	RAVEN_MODULE_LOG_PANIC = 3,
};

/* The loader keeps this record and its length-delimited name live through
 * unload. Subscribers may account for enabled probes in nenabled. */
struct raven_module_identity {
	const char *name;
	size_t name_length;
	uint32_t nenabled;
};

typedef void raven_module_loaded_fn(void *, struct raven_module_identity *);
typedef void raven_module_unload_try_fn(void *, struct raven_module_identity *, int *);

struct raven_module_credentials {
	uint32_t uid, euid, suid;
	uint32_t gid, egid, sgid;
};

struct raven_module_thread_ids {
	uint64_t pid, ppid, tid;
};

struct raven_module_boot_file {
	const uint8_t *data;
	size_t size;
};

/* ABI v1 resolves memcpy, memmove, memset, and memcmp for freestanding code.
 * Current kernels also resolve memchr, strcmp, strcpy, strlcat, strlen,
 * strncmp, and strncpy. These routines operate on module-owned buffers;
 * use the usercopy callbacks for addresses in user space. */

#define RAVEN_MODULE_EXECNAME_CAPACITY 20

struct raven_module_process_identity {
	const void *token;
	uint64_t pid;
};

struct raven_module_syscall_name {
	uint64_t number;
	const char *name;
	size_t length;
};

struct raven_module_syscall_event {
	uint64_t number;
	uint64_t arguments[6];
	int64_t result;
	uint32_t error;
};

typedef void raven_module_syscall_probe_fn(const struct raven_module_syscall_event *);
typedef void raven_module_sched_probe_fn(uint64_t next_tid, uint64_t next_pid);

struct raven_module_api_v1 {
	uint32_t version;
	uint32_t size;
	/* Zeroed allocation, or NULL if the request cannot be satisfied. */
	void *(*allocate)(size_t size, size_t alignment);
	/* Release with the original size and alignment. NULL is accepted. */
	void (*release)(void *address, size_t size, size_t alignment);
	/* Nanoseconds on Raven's monotonic clock. */
	uint64_t (*monotonic_ns)(void);
	/* Nanoseconds since the Unix epoch, using the kernel's cached clock. */
	uint64_t (*realtime_ns)(void);
	/* Copy against the active user address space in thread context. Return
	 * zero or positive errno. Zero bytes touch neither pointer; a fault can
	 * leave a partial copy. The kernel buffer must be valid for the copy.
	 * Check size before using these appended fields. */
	int (*copy_from_user)(const void *user, void *kernel, size_t size);
	int (*copy_to_user)(const void *kernel, void *user, size_t size);
	/* Maximum CPU slots and the current CPU's slot. The caller must prevent
	 * migration across any operation that uses a returned slot. */
	uint32_t cpu_capacity;
	uint32_t (*current_cpu)(void);
	/* Nonrecursive blocking mutexes for thread context. These callbacks
	 * never pin the owner to its current CPU. */
	void (*mutex_init)(struct raven_module_mutex *);
	void (*mutex_destroy)(struct raven_module_mutex *);
	void (*mutex_enter)(struct raven_module_mutex *);
	void (*mutex_exit)(struct raven_module_mutex *);
	int (*mutex_owned)(const struct raven_module_mutex *);
	/* Zeroed allocation from the mapped heap, or NULL. Never grows the
	 * heap or waits for the allocator lock. Release with the original layout. */
	void *(*allocate_nosleep)(size_t size, size_t alignment);
	/* Enter Raven's allocation-error handler. This callback never returns. */
	void (*allocation_failed)(size_t size, size_t alignment);
	/* Copy a coherent snapshot of the current process's IDs. Return zero
	 * or positive errno, leaving the output unchanged on failure. */
	int (*current_credentials)(struct raven_module_credentials *);
	uint32_t timer_hz;
	/* Prepare the kernel worker once before using any callouts. */
	int (*callout_prepare)(void);
	void (*callout_init)(struct raven_module_callout *);
	/* Schedule in thread context after at least one timer tick. Returns
	 * one if replacing a pending callback, zero otherwise. */
	int (*callout_reset)(struct raven_module_callout *, int,
	    raven_module_callout_fn *, void *);
	/* Cancel pending work and wait for an in-flight callback. No further
	 * resets are accepted until the owner initializes the storage again. */
	void (*callout_drain)(struct raven_module_callout *);
	/* Publish up to 256 readable bytes from a module buffer. The panic
	 * level enters the kernel panic handler and does not return. */
	void (*diagnostic)(uint32_t level, const char *body, size_t length);
	/* A serial task queue for thread-context work. Dispatch returns a
	 * nonzero task ID on success. A zero wait flag forbids heap growth. */
	int (*taskq_init)(struct raven_module_taskq *);
	uint64_t (*taskq_dispatch)(struct raven_module_taskq *, int,
	    raven_module_task_fn *, void *);
	/* Quiesce external dispatchers before destroy. Destroy closes the queue
	 * and waits for queued and active callbacks. Call from outside the worker. */
	void (*taskq_destroy)(struct raven_module_taskq *);
	/* Register one observer of authenticated module lifecycle events. An
	 * unload callback may veto by setting the supplied positive errno. */
	int (*module_watch)(void *, raven_module_loaded_fn *, raven_module_unload_try_fn *);
	/* Unregister and quiesce the matching observer, outside its callbacks. */
	void (*module_unwatch)(void *);
	/* Optional kernel debugger entry. NULL when no backend is configured. */
	void (*debugger_enter)(const char *reason, const char *message);
	/* Number of online CPU slots after boot-time SMP bring-up. Slots are
	 * numbered from zero with no holes and stay fixed for this boot. */
	uint32_t (*online_cpus)(void);
	/* Run a bounded, nonblocking action on one CPU or all (-1), with
	 * local interrupts masked on each target. Call from thread context
	 * without spinlocks. Zero means all targets completed; a positive
	 * errno can mean partial execution, but no action remains pending. */
	int (*cpu_call)(int cpu, raven_module_cpu_fn *, void *argument);
	/* Inspect a live module mutex without waiting for the turnstile lock.
	 * On success, owner is NULL or a thread identity, not an owned reference.
	 * On error, the output is unchanged. */
	int (*mutex_owner)(const struct raven_module_mutex *, const void **owner);
	/* Copy the current PID, parent PID, and THREAD_SELF ID. Does not wait
	 * for the scheduler or process. On error the output is unchanged. */
	int (*current_thread_ids)(struct raven_module_thread_ids *);
	/* Read-only view of an exact /boot/ path in the verified initfs. The
	 * bytes remain live for the lifetime of the kernel. */
	int (*boot_file)(const char *path, size_t length, struct raven_module_boot_file *);
	/* Copy 16 bytes of qualified kernel entropy in thread context.
	 * On error the output is unchanged. */
	int (*random_seed)(uint8_t *seed);
	/* Total physical bytes managed by Raven, for thread-context budgets. */
	uint64_t (*managed_memory_bytes)(void);
	/* Mask interrupts locally and restore the saved state on the same CPU.
	 * Restore nested cookies in reverse order. */
	uintptr_t (*interrupt_disable)(void);
	void (*interrupt_restore)(uintptr_t cookie);
	/* Atomic panic-state snapshot, including from probe context. */
	bool (*kernel_panicking)(void);
	/* Compare-only token for the running thread, or NULL if unpublished.
	 * It matches mutex_owner and conveys no reference or readable layout. */
	const void *(*current_thread_tag)(void);
	/* Copy one scalar from the current thread's user or provider frame.
	 * Use native DTrace regset indices, after translating legacy x86 indices.
	 * Return ENOENT for no frame, EINVAL for an unsupported index, and leave
	 * the output unchanged on error. No trap-frame pointer crosses the ABI. */
	int (*current_register)(bool user, uint32_t index, uint64_t *value);
	/* Read time charged to the current thread, excluding off-CPU time. */
	uint64_t (*current_runtime_ns)(void);
	/* Pause/resume its clock around the outer trace probe with IRQs masked. */
	void (*trace_runtime_pause)(bool pause);
	/* Copy the current executable basename or the packed, NUL-separated
	 * exec argv. The name is truncated to fit. An argv that does not fit
	 * returns ENOSPC. Missing argv returns ENOENT. No bytes are copied on
	 * error. */
	int (*copy_exec_metadata)(bool arguments, uint8_t *dest, size_t capacity,
	    size_t *written);
	/* Most recent native syscall error on the current thread, or zero. */
	uint32_t (*current_syscall_errno)(void);
	/* Includes the current process itself. Return an errno if a bounded,
	 * nonblocking lookup cannot determine the answer. */
	int (*current_progeny_of)(int32_t ancestor, bool *matches);
	/* Monotonic kernel thread identity independent of the reusable user TID. */
	uint64_t (*current_thread_sequence)(void);
	/* Queue a standard process signal for the current thread's user return. */
	int (*post_trace_signal)(uint64_t signo);
	/* Borrow the current process's opaque identity and PID during this call. */
	int (*current_process_identity)(struct raven_module_process_identity *identity);
	/* Helper storage is private to the module and serialized by its engine.
	 * Process tokens are borrowed for a call and must not be retained. */
	void *(*process_helper_get)(const void *process);
	void (*process_helper_set)(const void *process, void *helper);
	uint64_t (*process_pid)(const void *process);
	/* child != NULL for fork; otherwise retire the process image's helpers
	 * on exec or exit. Watchers must clear helpers before unwatching. */
	int (*process_watch)(void (*change)(const void *process, const void *child));
	void (*process_unwatch)(void);
	/* Walk the current kernel stack from a frame address. A NULL output only
	 * counts frames. The returned count is bounded by the supplied capacity. */
	size_t (*kernel_stack)(uintptr_t frame, size_t skip, uintptr_t *pcs, size_t capacity);
	/* Copy only present ordinary user pages. No paging or copy-on-write.
	 * String transfers stop at and include the first NUL. Failure may leave
	 * a prefix copied; *fault receives the offending user address. */
	int (*probe_usercopy)(uint64_t user, uint8_t *kernel, size_t length,
	    bool write, bool string, uint64_t *fault);
	/* Read an aligned word confined to the current thread's kernel stack. */
	int (*kernel_stack_word)(uintptr_t address, uint64_t *value);
	/* Reject user, MMIO and reserved addresses. Kernel reads use a native
	 * fixup, so an unmapped address still fails even in an allowed range. */
	bool (*kernel_range)(uintptr_t address, size_t length);
	int (*kernel_read)(uintptr_t address, void *target, size_t length);
	/* Publish the engine's control endpoints. NULL callbacks unpublish;
	 * unpublish returns EBUSY while requests or open descriptions remain. */
	int (*dtrace_device)(int (*open)(uint32_t, void **),
	    int (*ioctl)(void *, uint32_t, void *, size_t), void (*close)(void *));
	/* Enumerate the named native syscall table; ENOENT ends the walk.
	 * The returned name is immutable and bounded by length. */
	int (*syscall_name)(size_t index, struct raven_module_syscall_name *);
	/* Publish an entry or return hook, or clear that hook with NULL.
	 * The synchronous callback borrows the event until it returns, runs
	 * with interrupts masked, and must not sleep. After clearing, use a
	 * CPU rendezvous before freeing any storage visible to the callback. */
	void (*syscall_hook)(bool returning, raven_module_syscall_probe_fn *);
	/* Same masking, nonblocking and retirement rules as syscall_hook.
	 * Off-CPU receives the incoming TID and PID; on-CPU receives zeroes. */
	void (*sched_hook)(bool on_cpu, raven_module_sched_probe_fn *);
};

/* A nonzero init result refuses the module. Init must undo its side effects on failure. */
int32_t raven_module_init(const struct raven_module_api_v1 *);

/* A nonzero fini result leaves the module loaded. */
int32_t raven_module_fini(void);

#endif
