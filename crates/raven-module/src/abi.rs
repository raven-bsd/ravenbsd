// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Rust declarations matching the module lifecycle C ABI in `include/raven_module.h`.

use core::ffi::{c_char, c_int, c_void};

/// Version understood by the kernel loader.
pub const ABI_V1: u32 = 1;

/// Deferred callback run in kernel thread context.
pub type ModuleCalloutFn = unsafe extern "C" fn(argument: *mut c_void);

/// Work item run on the deferred task worker.
pub type ModuleTaskFn = unsafe extern "C" fn(argument: *mut c_void);

/// Bounded, nonblocking action run with local interrupts masked on a target CPU.
pub type ModuleCpuFn = unsafe extern "C" fn(argument: *mut c_void);

/// Stable identity passed to module lifecycle observers.
#[repr(C)]
pub struct ModuleIdentity {
    /// Length-delimited module name owned by the loader.
    pub name: *const u8,
    /// Number of bytes in the exact module name.
    pub name_length: usize,
    /// Enabled probe count, maintained by the provider under the engine's lock.
    pub nenabled: u32,
}

/// Called once the authenticated module has initialized.
pub type ModuleLoadedFn = unsafe extern "C" fn(argument: *mut c_void, module: *mut ModuleIdentity);

/// Called before teardown, with a writable zero-initialized errno to veto it.
pub type ModuleUnloadTryFn =
    unsafe extern "C" fn(argument: *mut c_void, module: *mut ModuleIdentity, error: *mut c_int);

/// Snapshot of the current process's real, effective and saved IDs.
#[repr(C)]
pub struct ModuleCredentials {
    /// Real user ID.
    pub uid: u32,
    /// Effective user ID.
    pub euid: u32,
    /// Saved user ID.
    pub suid: u32,
    /// Real group ID.
    pub gid: u32,
    /// Effective group ID.
    pub egid: u32,
    /// Saved group ID.
    pub sgid: u32,
}

/// Identity of the running thread and its process, with no retained pointers.
#[repr(C)]
pub struct ModuleThreadIds {
    /// Process ID (zero for the kernel process).
    pub pid: u64,
    /// Parent process ID.
    pub ppid: u64,
    /// Stable thread ID reported by THREAD_SELF.
    pub tid: u64,
}

/// Read-only bytes in the verified boot initfs.
#[repr(C)]
pub struct ModuleBootFile {
    /// Borrowed for the lifetime of the kernel.
    pub data: *const u8,
    /// Length of the file in bytes.
    pub size: usize,
}

/// Read-only API table passed to the module's entry point.
#[repr(C)]
pub struct ModuleApiV1 {
    /// Version of this table.
    pub version: u32,
    /// Size in bytes, including any fields appended in this version.
    pub size: u32,
    /// Attempt a zeroed allocation with the given size and alignment.
    pub allocate: extern "C" fn(size: usize, alignment: usize) -> *mut c_void,
    /// Return a live allocation using its exact original size and alignment.
    pub release: unsafe extern "C" fn(address: *mut c_void, size: usize, alignment: usize),
    /// Nanoseconds on Raven's monotonic clock.
    pub monotonic_ns: extern "C" fn() -> u64,
    /// Nanoseconds since the Unix epoch, using the kernel's cached clock.
    pub realtime_ns: extern "C" fn() -> u64,
    /// Copy from the active user address space into a valid writable kernel buffer.
    pub copy_from_user:
        unsafe extern "C" fn(user: *const c_void, kernel: *mut c_void, size: usize) -> c_int,
    /// Copy from a valid readable kernel buffer into the active user address space.
    pub copy_to_user:
        unsafe extern "C" fn(kernel: *const c_void, user: *mut c_void, size: usize) -> c_int,
    /// Maximum number of slots in the kernel's per-CPU tables.
    pub cpu_capacity: u32,
    /// Slot of the CPU executing the call.
    pub current_cpu: extern "C" fn() -> u32,
    /// Initialize suitably aligned opaque mutex storage.
    pub mutex_init: unsafe extern "C" fn(mutex: *mut c_void),
    /// Destroy an idle mutex after all users have quiesced.
    pub mutex_destroy: unsafe extern "C" fn(mutex: *mut c_void),
    /// Acquire a nonrecursive mutex in thread context.
    pub mutex_enter: unsafe extern "C" fn(mutex: *mut c_void),
    /// Release a mutex owned by the current thread.
    pub mutex_exit: unsafe extern "C" fn(mutex: *mut c_void),
    /// Test whether the current thread owns a mutex.
    pub mutex_owned: unsafe extern "C" fn(mutex: *const c_void) -> c_int,
    /// Attempt a zeroed allocation without heap growth or waiting on the allocator lock.
    pub allocate_nosleep: extern "C" fn(size: usize, alignment: usize) -> *mut c_void,
    /// Enter the kernel's allocation-error handler.
    pub allocation_failed: extern "C" fn(size: usize, alignment: usize) -> !,
    /// Copy the current process credentials, returning a positive errno on failure.
    pub current_credentials: unsafe extern "C" fn(out: *mut ModuleCredentials) -> c_int,
    /// Rate used by relative callout deadlines, in ticks per second.
    pub timer_hz: u32,
    /// Start the deferred callout service, or return a positive errno.
    pub callout_prepare: extern "C" fn() -> c_int,
    /// Initialize suitably aligned, stable callout storage.
    pub callout_init: unsafe extern "C" fn(callout: *mut c_void),
    /// Schedule or replace a deferred callback; returns one if it replaced a pending call.
    pub callout_reset: unsafe extern "C" fn(
        callout: *mut c_void,
        ticks: c_int,
        function: ModuleCalloutFn,
        argument: *mut c_void,
    ) -> c_int,
    /// Cancel and quiesce a callout, rejecting resets until it is initialized again.
    pub callout_drain: unsafe extern "C" fn(callout: *mut c_void),
    /// Publish at most 256 bytes. Levels 1 and 2 log info and warnings; 3 panics.
    pub diagnostic: unsafe extern "C" fn(level: u32, body: *const u8, len: usize),
    /// Initialize suitably aligned, stable queue storage and start the worker as needed.
    pub taskq_init: unsafe extern "C" fn(queue: *mut c_void) -> c_int,
    /// Enqueue work, returning a nonzero task ID or zero if it was not accepted.
    pub taskq_dispatch: unsafe extern "C" fn(
        queue: *mut c_void,
        wait: c_int,
        function: ModuleTaskFn,
        argument: *mut c_void,
    ) -> u64,
    /// Close a queue and wait for accepted work. Quiesce external dispatchers first;
    /// the task worker itself must not call this entry.
    pub taskq_destroy: unsafe extern "C" fn(queue: *mut c_void),
    /// Register the module lifecycle observer, or return a positive errno.
    pub module_watch: extern "C" fn(
        argument: *mut c_void,
        loaded: ModuleLoadedFn,
        unload_try: ModuleUnloadTryFn,
    ) -> c_int,
    /// Remove the observer using the same argument and wait for its callbacks.
    pub module_unwatch: extern "C" fn(argument: *mut c_void),
    /// Optional debugger entry with two NUL-terminated strings.
    pub debugger_enter: Option<unsafe extern "C" fn(reason: *const c_char, message: *const c_char)>,
    /// Number of online CPUs, whose logical slots are dense from zero.
    pub online_cpus: extern "C" fn() -> u32,
    /// Run synchronously on one CPU or all CPUs (-1). No callbacks remain
    /// pending on return, including when a delivery fails.
    pub cpu_call:
        unsafe extern "C" fn(cpu: c_int, action: Option<ModuleCpuFn>, arg: *mut c_void) -> c_int,
    /// Take a nonblocking owner snapshot of a live module mutex.
    pub mutex_owner: unsafe extern "C" fn(mutex: *const c_void, owner: *mut *const c_void) -> c_int,
    /// Take a nonblocking snapshot of the calling context's numeric identities.
    pub current_thread_ids: unsafe extern "C" fn(out: *mut ModuleThreadIds) -> c_int,
    /// Borrow a file by its exact path under `/boot/` in the verified initfs.
    pub boot_file: unsafe extern "C" fn(*const u8, usize, *mut ModuleBootFile) -> c_int,
    /// Write 16 bytes from the qualified kernel entropy pool, or return an errno.
    pub random_seed: unsafe extern "C" fn(output: *mut u8) -> c_int,
    /// Total physical bytes tracked by the frame allocator.
    pub managed_memory_bytes: extern "C" fn() -> u64,
    /// Mask local interrupts and return a cookie for the previous state.
    pub interrupt_disable: extern "C" fn() -> u64,
    /// Restore a cookie returned on this CPU, in reverse order for nested calls.
    pub interrupt_restore: extern "C" fn(cookie: u64),
    /// True once any CPU has entered the kernel panic handler.
    pub kernel_panicking: extern "C" fn() -> bool,
    /// Opaque running-thread identity in the same representation as mutex_owner.
    pub current_thread_tag: extern "C" fn() -> *const c_void,
    /// Read a native DTrace regset index from the current user or provider frame.
    pub current_register: unsafe extern "C" fn(user: bool, index: u32, value: *mut u64) -> c_int,
    /// Time charged to the current thread, excluding time off CPU.
    pub current_runtime_ns: extern "C" fn() -> u64,
    /// Pause or resume the current thread's clock with local interrupts masked.
    pub trace_runtime_pause: extern "C" fn(pause: bool),
    /// Copy the current executable's basename or its packed exec argv.
    pub copy_exec_metadata: unsafe extern "C" fn(
        arguments: bool,
        dest: *mut u8,
        capacity: usize,
        written: *mut usize,
    ) -> c_int,
    /// Most recent native syscall error on the current thread, or zero.
    pub current_syscall_errno: extern "C" fn() -> u32,
    /// Determine whether the current process is or descends from a PID.
    pub current_progeny_of: unsafe extern "C" fn(ancestor: i32, matches: *mut bool) -> c_int,
    /// Kernel thread sequence independent of the reusable user TID.
    pub current_thread_sequence: extern "C" fn() -> u64,
    /// Queue a standard process signal for the current thread's user return.
    pub post_trace_signal: extern "C" fn(signo: u64) -> c_int,
    /// Borrow the current process identity for this kernel call.
    pub current_process_identity: unsafe extern "C" fn(*mut ModuleProcessIdentity) -> c_int,
    /// Read the module's helper pointer for a borrowed process.
    pub process_helper_get: unsafe extern "C" fn(process: *const c_void) -> *mut c_void,
    /// Publish or clear the module's helper pointer for a borrowed process.
    pub process_helper_set: unsafe extern "C" fn(process: *const c_void, helper: *mut c_void),
    /// Read a borrowed process's numeric identity.
    pub process_pid: unsafe extern "C" fn(process: *const c_void) -> u64,
    /// Observe process fork and image retirement events.
    pub process_watch: extern "C" fn(change: ModuleProcessChangeFn) -> c_int,
    /// Stop new process notifications and wait for entered callbacks.
    pub process_unwatch: extern "C" fn(),
    /// Walk or count up to `capacity` kernel frames from a validated starting frame.
    pub kernel_stack:
        unsafe extern "C" fn(frame: usize, skip: usize, pcs: *mut usize, capacity: usize) -> usize,
    /// Copy present user memory without paging or copy-on-write. Reports the failed user address.
    pub probe_usercopy: unsafe extern "C" fn(
        user: u64,
        kernel: *mut u8,
        length: usize,
        write: bool,
        string: bool,
        fault: *mut u64,
    ) -> c_int,
    /// Read an aligned word confined to the current thread's kernel stack.
    pub kernel_stack_word: unsafe extern "C" fn(address: usize, value: *mut u64) -> c_int,
    /// Check whether an address range is in ordinary kernel memory.
    pub kernel_range: extern "C" fn(address: usize, length: usize) -> bool,
    /// Copy kernel memory through a dedicated fault fixup.
    pub kernel_read:
        unsafe extern "C" fn(address: usize, target: *mut c_void, length: usize) -> c_int,
    /// Publish or unpublish the authenticated DTrace control callbacks.
    pub dtrace_device: extern "C" fn(
        Option<ModuleDtraceOpen>,
        Option<ModuleDtraceIoctl>,
        Option<ModuleDtraceClose>,
    ) -> c_int,
    /// Enumerate named native syscall table entries.
    pub syscall_name: unsafe extern "C" fn(index: usize, out: *mut ModuleSyscallName) -> c_int,
    /// Publish or clear one phase of the synchronous syscall provider.
    pub syscall_hook: extern "C" fn(returning: bool, probe: Option<ModuleSyscallProbe>),
    /// Publish or clear the synchronous on-CPU or off-CPU scheduler callback.
    pub sched_hook: extern "C" fn(on_cpu: bool, probe: Option<ModuleSchedProbe>),
}

/// One named native syscall, with an immutable kernel string bounded by length.
#[repr(C)]
pub struct ModuleSyscallName {
    /// Raven ABI syscall number.
    pub number: u64,
    /// Pointer to the name used by the native syscall table.
    pub name: *const u8,
    /// Bytes in the name.
    pub length: usize,
}

/// One synchronous native syscall event; all values are scalar snapshots.
#[repr(C)]
pub struct ModuleSyscallEvent {
    /// Raven ABI syscall number.
    pub number: u64,
    /// Raw argument slots in native ABI order.
    pub arguments: [u64; 6],
    /// Native signed return word; zero on entry.
    pub result: i64,
    /// Positive errno on a failed return, zero otherwise.
    pub error: u32,
}

/// Nonblocking per-phase syscall callback, with a borrowed event.
pub type ModuleSyscallProbe = unsafe extern "C" fn(*const ModuleSyscallEvent);

/// Nonblocking scheduler callback. Off-CPU receives the incoming TID and PID;
/// on-CPU receives zeroes. The current thread is the thread being traced.
pub type ModuleSchedProbe = unsafe extern "C" fn(next_tid: u64, next_pid: u64);

/// Create a module-owned open description.
pub type ModuleDtraceOpen = unsafe extern "C" fn(u32, *mut *mut c_void) -> c_int;
/// Process an aligned BSD ioctl payload staged by the kernel.
pub type ModuleDtraceIoctl = unsafe extern "C" fn(*mut c_void, u32, *mut c_void, usize) -> c_int;
/// Release a description after its last handle and in-flight request.
pub type ModuleDtraceClose = unsafe extern "C" fn(*mut c_void);

/// A process token borrowed from the caller and its numeric identifier.
#[repr(C)]
pub struct ModuleProcessIdentity {
    /// Opaque process object, valid for the duration of the current kernel call.
    pub token: *const c_void,
    /// The process's current numeric identity.
    pub pid: u64,
}

/// Notify with a child on fork and without one on exec or exit.
pub type ModuleProcessChangeFn = unsafe extern "C" fn(process: *const c_void, child: *const c_void);

/// Return zero on success, or undo any partial setup and return an error.
pub type ModuleInit = unsafe extern "C" fn(api: *const ModuleApiV1) -> i32;

/// Return zero on success, or leave the active module intact and return an error.
pub type ModuleFini = unsafe extern "C" fn() -> i32;
