// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! System call dispatch shared by x86-64 and aarch64.
//!
//! The handler bodies speak one [`SyscallFrame`] with the historical x86-64 register names. Each
//! architecture marshals its entry frame into it: x86-64 takes `rax`/`rdi`/... straight from the
//! `syscall` stub, aarch64 maps the `svc #0` convention (`x8` number, `x0..x5` arguments) onto
//! `rax`/`rdi`/`rsi`/`rdx`/`r10`/`r8`/`r9`. The result travels back in the architecture's return
//! register.

pub mod basic;
/// Console input is a COM1/PL011 device path.
pub mod debug_read;
pub mod driver;
/// `DTRACE_*` provider control syscalls (S57).
pub mod dtrace;
/// K208 raw duplex endpoint pair/shutdown syscalls.
pub mod duplex;
pub mod event;
pub mod exec;
pub mod fb_info;
pub mod file_backing;
pub mod futex;
pub mod handle_xfer;
/// Scheme IPC (`0x60..0x69`) is shared by x86-64 and aarch64.
pub mod ipc;
/// Kernel log ring reader (`KLOG_READ`, S51b).
pub mod klog;
/// Linux-personality trap routing to the per-process userspace handler (S41).
pub mod linux;
pub mod memory_ctl;
mod observe;
mod path_ctl;
pub mod pipe;
pub mod priority;
pub mod process_ctl;
pub mod record_lock;
pub mod sysinfo;
pub mod thread;
/// `TRACE_SET` (R-OBS-6): the calling thread's current trace id.
pub mod trace;
pub mod tty;
/// `USER_COPY` (S173b): fault-safe copy between two ranges of the caller's address space.
pub mod user_copy;

use core::sync::atomic::Ordering;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::Personality;

use crate::process;

/// AArch64 accounts the enclosing SVC in the vector entry and restore paths.
fn dispatch(
    frame: &SyscallFrame,
    replacement: &mut Option<process::exec::ExecContext>,
) -> Result<usize, Errno> {
    crate::sched::s920_note_syscall();
    crate::sched::with_current_thread(|thread| {
        thread.observed_syscall.store(frame.rax, Ordering::Relaxed);
    });
    #[cfg(target_arch = "x86_64")]
    let start = crate::time::now_ns();
    #[cfg(feature = "boot-modules")]
    let mut trace_native = false;
    let result = dispatch_inner(
        frame,
        replacement,
        #[cfg(feature = "boot-modules")]
        &mut trace_native,
    );
    file_backing::reclaim();
    #[cfg(feature = "boot-modules")]
    {
        crate::module::record_syscall_result(&result);
        if trace_native {
            crate::module::syscall_probes::returned(frame, &result);
        }
    }
    // S57/K660: the return probe observes the same result the caller receives. A call that never
    // returns (process or thread exit) never reaches this point and has no return record.
    dtrace::syscall_return_probe(frame, &result);
    #[cfg(target_arch = "x86_64")]
    let elapsed = crate::time::now_ns().saturating_sub(start);
    crate::sched::with_current_thread(|thread| {
        thread
            .observed_syscall
            .store(raven_abi::observe::NO_WAIT_SYSCALL, Ordering::Relaxed);
        #[cfg(target_arch = "x86_64")]
        {
            let off_cpu = thread.syscall_off_cpu_ns.swap(0, Ordering::Relaxed);
            let on_cpu = elapsed.saturating_sub(off_cpu);
            thread.process.system_ns.fetch_add(on_cpu, Ordering::AcqRel);
        }
    });
    result
}

/// Register view shared by every syscall handler.
///
/// The field names are the x86-64 ABI names because the handler bodies predate aarch64; the
/// aarch64 entry marshals `x8`/`x0..x5` into the same slots.
#[derive(Clone, Copy, Debug, Default)]
pub struct SyscallFrame {
    /// Syscall number.
    pub rax: u64,
    /// First argument.
    pub rdi: u64,
    /// Second argument.
    pub rsi: u64,
    /// Third argument.
    pub rdx: u64,
    /// Fourth argument.
    pub r10: u64,
    /// Fifth argument.
    pub r8: u64,
    /// Sixth argument.
    pub r9: u64,
}

/// Dispatch one syscall frame and return its raw result.
fn dispatch_inner(
    frame: &SyscallFrame,
    replacement: &mut Option<process::exec::ExecContext>,
    #[cfg(feature = "boot-modules")] trace_native: &mut bool,
) -> Result<usize, Errno> {
    // S41: a Linux-personality process never enters the native table. Route the
    // raw number to the process handler before interpreting any native meaning;
    // in particular Linux `write` (1) must not reach native `EXIT`.
    //
    // The native fast path only needs the personality bit, so it reads it through the per-CPU
    // current-thread shortcut. The owning process reference is resolved inside the Linux branch,
    // where the handler may block and the temporary reference is dropped by the normal unwind.
    let linux = crate::sched::with_current_thread(|thread| {
        thread.process.personality.lock().personality == Personality::Linux
    })
    .unwrap_or(false);
    if linux && let Some(caller) = process::current() {
        return match linux::trap(&caller, frame) {
            Ok(value) => Ok(value as usize),
            Err(error) => process::exit_process(error.to_ret() as i32),
        };
    }
    let number = usize::try_from(frame.rax).unwrap_or(usize::MAX);
    if number == raven_abi::syscall::DTRACE_ENGINE_CONTROL {
        #[cfg(feature = "boot-modules")]
        return crate::module::dtrace_device::control(frame);
        #[cfg(not(feature = "boot-modules"))]
        return Err(Errno::ENOSYS);
    }
    // S57: DTrace control calls are dispatched before the native table and are not traced
    // themselves; every other native call fires the syscall-entry probe first.
    if dtrace::is_control(number) {
        return dtrace::dispatch(number, frame);
    }
    #[cfg(feature = "boot-modules")]
    {
        // The handler may change the caller's personality. Match the return
        // probe to the dispatch path chosen on entry.
        *trace_native = true;
        crate::module::syscall_probes::entry(frame);
    }
    dtrace::syscall_probe(frame);
    if number == raven_abi::syscall::SYSTEM_LOG {
        return klog::system_log(frame);
    }
    if number == process_ctl::PROC_FORK {
        return process_ctl::fork(frame);
    }
    if number == raven_abi::syscall::PROC_REBOOT {
        return process_ctl::reboot(frame);
    }
    if number == raven_abi::syscall::PROC_CHROOT {
        return process_ctl::chroot(frame);
    }
    if number == raven_abi::syscall::VFS_PATH_CTL {
        return path_ctl::dispatch(frame);
    }
    if number == ipc::PREAD {
        return ipc::pread(frame);
    }
    if number == ipc::PWRITE {
        return ipc::pwrite(frame);
    }
    if number == ipc::SEEK {
        return ipc::seek(frame);
    }
    if number == ipc::OPEN_NODE {
        return ipc::open_node_syscall(frame);
    }
    if number == ipc::OPEN_BYTES {
        return ipc::open_bytes_syscall(frame);
    }
    if number == raven_abi::syscall::MSYNC {
        return memory_ctl::msync(frame);
    }
    if number == exec::PROC_EXEC {
        *replacement = Some(exec::exec(frame)?);
        return Ok(0);
    }
    if number == duplex::DUPLEX_PAIR {
        return duplex::pair(frame);
    }
    if number == duplex::DUPLEX_SHUTDOWN {
        return duplex::shutdown(frame);
    }
    if number == duplex::DUPLEX_SENDMSG {
        return duplex::sendmsg(frame);
    }
    if number == duplex::DUPLEX_RECVMSG {
        return duplex::recvmsg(frame);
    }
    if number == duplex::DUPLEX_PEERCRED {
        return duplex::peercred(frame);
    }
    if number == pipe::PIPE {
        return pipe::pipe(frame);
    }
    if number == pipe::PIPE2 {
        return pipe::pipe2(frame);
    }
    if number == priority::GETPRIORITY {
        return priority::getpriority(frame);
    }
    if number == priority::SETPRIORITY {
        return priority::setpriority(frame);
    }
    if number == priority::NICE {
        return priority::nice(frame);
    }
    if number == priority::SCHED_GET_PRIORITY_MAX {
        return priority::sched_get_priority_max(frame);
    }
    if number == priority::SCHED_GET_PRIORITY_MIN {
        return priority::sched_get_priority_min(frame);
    }
    if number == priority::SCHED_SETSCHEDULER {
        return priority::sched_setscheduler(frame);
    }
    if number == priority::SCHED_GETSCHEDULER {
        return priority::sched_getscheduler(frame);
    }
    if number == tty::PROC_CTTY_SET {
        return tty::set_ctty(frame);
    }
    if number == tty::PROC_CTTY_GET {
        return tty::get_pgrp(frame);
    }
    if number == tty::PROC_CTTY_SET_FG {
        return tty::set_pgrp(frame);
    }
    if number == tty::PROC_CTTY_HANDLE {
        return tty::ctty_handle();
    }
    if number == process_ctl::PROC_SELF_INFO {
        return process_ctl::self_info(frame);
    }
    if number == process_ctl::PROC_SETPGID {
        return process_ctl::setpgid(frame);
    }
    if number == process_ctl::PROC_SETSID {
        return process_ctl::setsid();
    }
    if number == raven_abi::syscall::PROC_SETLOGIN {
        return process_ctl::setlogin(frame);
    }
    if number == raven_abi::syscall::PROC_GETLOGIN {
        return process_ctl::getlogin(frame);
    }
    if number == process_ctl::PROC_SETCRED {
        return process_ctl::setcred(frame);
    }
    if number == process_ctl::PROC_PID_INFO {
        return process_ctl::pid_info(frame);
    }
    if number == process_ctl::PROC_SET_COMMAND {
        return process_ctl::set_command(frame);
    }
    if number == process_ctl::PROC_SETCRED_EX {
        return process_ctl::setcred_ex(frame);
    }
    if number == process_ctl::PROC_HANDLE_INFO {
        return process_ctl::handle_info(frame);
    }
    if number == process_ctl::PROC_EXEC_CRED {
        return process_ctl::exec_cred(frame);
    }
    if number == process_ctl::PROC_CRED_INFO {
        return process_ctl::cred_info(frame);
    }
    if number == process_ctl::PROC_GETGROUPS {
        return process_ctl::getgroups(frame);
    }
    if number == process_ctl::PROC_WAIT_EX {
        return process_ctl::wait_ex(frame);
    }
    if number == raven_abi::syscall::PROC_WAIT6 {
        return process_ctl::wait6(frame);
    }
    if number == process_ctl::PROC_GETPGID {
        return process_ctl::getpgid(frame);
    }
    if number == process_ctl::PROC_SIGNAL {
        return process_ctl::signal(frame);
    }
    if number == process_ctl::PROC_SIGRECV {
        return process_ctl::sigrecv(frame);
    }
    if number == process_ctl::PROC_SIGRECV_EX {
        return process_ctl::sigrecv_ex(frame);
    }
    if number == process_ctl::PROC_SIGQUEUE {
        return process_ctl::sigqueue(frame);
    }
    if number == process_ctl::PROC_TIMES {
        return process_ctl::times(frame);
    }
    if number == process_ctl::PROC_GETRUSAGE {
        return process_ctl::getrusage(frame);
    }
    if number == process_ctl::PROC_GETRLIMIT {
        return process_ctl::getrlimit(frame);
    }
    if number == process_ctl::PROC_SETRLIMIT {
        return process_ctl::setrlimit(frame);
    }
    if number == raven_abi::syscall::PROC_UMASK {
        return process_ctl::umask(frame);
    }
    if number == raven_abi::syscall::PROC_CREATION_CONTEXT {
        return process_ctl::creation_context(frame);
    }
    if number == raven_abi::syscall::PROC_DELEGATE {
        return process_ctl::delegate(frame);
    }
    if number == raven_abi::syscall::PROC_SET_PERSONALITY {
        return process_ctl::set_personality(frame);
    }
    if number == raven_abi::syscall::THREAD_SET_TLS {
        return thread::set_tls(frame);
    }
    if number == raven_abi::syscall::SIGACTION {
        return thread::sigaction(frame);
    }
    if number == raven_abi::syscall::SIGPROCMASK {
        return thread::sigprocmask(frame);
    }
    if number == raven_abi::syscall::SIGALTSTACK {
        return thread::sigaltstack(frame);
    }
    // S711 native provider operations: thread-directed send, authoritative pending query and
    // synchronous pending consumption with an atomic temporary mask.
    if number == raven_abi::syscall::THREAD_SIGQUEUE {
        return process_ctl::thread_sigqueue(frame);
    }
    if number == raven_abi::syscall::SIGPENDING {
        return process_ctl::sigpending(frame);
    }
    if number == raven_abi::syscall::SIGWAIT {
        return process_ctl::sigwait(frame);
    }
    if number == raven_abi::syscall::THREAD_KICK {
        return thread::kick(frame);
    }
    if number == raven_abi::syscall::THREAD_SELF {
        return thread::self_tid();
    }
    if number == raven_abi::syscall::ROBUST_LIST_SET {
        return thread::robust_list_set(frame);
    }
    if number == raven_abi::syscall::HANDLE_COPY {
        return handle_xfer::copy(frame);
    }
    if number == raven_abi::syscall::HANDLE_TRANSFER_FILE {
        return handle_xfer::transfer_to_file(frame);
    }
    if number == raven_abi::syscall::THREAD_EXIT_EX {
        thread::exit_ex(frame);
    }
    if number == raven_abi::signal::SIG_SETUP {
        return thread::sig_setup(frame);
    }
    if number == raven_abi::signal::SIGRESEND {
        return thread::sigresend(frame);
    }
    // C19: the kernel sigacts table (`sigaction`/`sigprocmask`/`sigaltstack`), raw constants
    // assigned by the lead in `raven_abi::syscall`.
    if number == raven_abi::syscall::SIGACTION {
        return thread::sigaction(frame);
    }
    if number == raven_abi::syscall::SIGPROCMASK {
        return thread::sigprocmask(frame);
    }
    if number == raven_abi::syscall::SIGALTSTACK {
        return thread::sigaltstack(frame);
    }
    // S72: wall-clock and entropy syscalls, dispatched by reviewer-assigned raw numbers that are
    // not yet `raven-abi` variants (see `basic::{GETRANDOM, CLOCK_SET}` for the required diff).
    if number == basic::GETRANDOM {
        return basic::getrandom(frame);
    }
    if number == basic::CLOCK_SET {
        return basic::clock_set(frame);
    }
    if number == raven_abi::syscall::CLOCK_ADJUST {
        return basic::clock_adjust(frame);
    }
    // Q3b: TRACE_SET (reviewer-assigned raw number 0x0B; not a Syscall variant).
    if number == raven_abi::syscall::TRACE_SET {
        return trace::trace_set(frame);
    }
    // P5c: RECORD_LOCK (reviewer-assigned raw number 0x0C; not a Syscall variant).
    if number == raven_abi::syscall::RECORD_LOCK {
        return record_lock::record_lock(frame);
    }
    // S51b: KLOG_READ (raw number 0x0E; not a Syscall variant).
    if number == raven_abi::syscall::KLOG_READ {
        return klog::read(frame);
    }
    // S173b: USER_COPY (raw number 0x8F; not a Syscall variant). 0x8E is PROC_WAIT6 (C21).
    if number == raven_abi::syscall::USER_COPY {
        return user_copy::user_copy(frame);
    }
    // PG-21: SYSINFO (raw number 0x0A; 0x09 is S72's CLOCK_SET).
    if number == raven_abi::syscall::SYSINFO {
        return sysinfo::get(frame);
    }
    if number == raven_abi::observe::OBSERVE {
        return observe::get(frame);
    }
    // Active linear framebuffer geometry (Pi 4 HDMI console session sizing).
    if matches!(
        number,
        raven_abi::syscall::FB_INFO | raven_abi::syscall::FB_CONSOLE_SIZE
    ) {
        return fb_info::get(frame);
    }
    // DMA1-R01: raw 0x77 DMA_SYNC (contract C22) before the enum dispatch.
    if number == raven_abi::syscall::DMA_SYNC {
        return crate::driver::dma_sync(frame);
    }
    // R06: raw 0x101 provider-owned file backing control (reserved `0x100..` pager range).
    if number == file_backing::FILE_BACKING_CTL {
        return file_backing::dispatch(frame);
    }
    // R06: raw 0x100 pager release descriptor (reserved `0x100..` pager range).
    if number == memory_ctl::PAGER_DESCRIBE {
        return memory_ctl::pager_describe(frame);
    }
    match Syscall::from_usize(number) {
        // EXIT is process-wide: every thread of the process terminates.
        Some(Syscall::EXIT) => {
            if let Some(current) = process::current() {
                // PID 1 halts inside the teardown before `sched::exit_thread` runs, so the
                // S920 counter line is emitted here while the calling process is still current.
                crate::sched::s920_trace_report(current.id);
            }
            process::exit_process(frame.rdi as i32)
        }
        // C16: authorized termination (contract crate owns the number and wording).
        Some(Syscall::PROC_TERMINATE) => process_ctl::terminate(frame),
        Some(Syscall::PROC_NAMESPACE) => process_ctl::namespace(frame),
        Some(Syscall::FUTEX) => futex::dispatch(frame),
        Some(Syscall::DEBUG_READ) => debug_read::handle(frame),
        Some(Syscall::THREAD_CREATE) => thread::create(frame),
        Some(Syscall::THREAD_EXIT) => thread::exit(frame),
        Some(Syscall::PROC_CREATE) => process_ctl::create(frame),
        Some(Syscall::PROC_WAIT) => process_ctl::wait(frame),
        Some(Syscall::MEMOBJ_CREATE) => memory_ctl::memobj_create(frame),
        Some(Syscall::PAGER_SUPPLY) => memory_ctl::pager_supply(frame),
        Some(Syscall::MAP) => memory_ctl::map(frame),
        Some(Syscall::UNMAP) => memory_ctl::unmap(frame),
        Some(Syscall::PROTECT) => memory_ctl::protect(frame),
        Some(Syscall::HANDLE_TRANSFER) => handle_xfer::transfer(frame),
        Some(call @ (Syscall::MMIO_CREATE | Syscall::BOOT_BLOB)) => driver::dispatch(call, frame),
        Some(call @ (Syscall::DMA_ALLOC | Syscall::DMA_INFO)) => driver::dispatch(call, frame),
        Some(call @ (Syscall::IRQ_CREATE | Syscall::IRQ_WAIT | Syscall::IRQ_ACK)) => {
            driver::dispatch(call, frame)
        }
        Some(
            call @ (Syscall::EVQ_CREATE
            | Syscall::EVQ_CTL
            | Syscall::EVQ_WAIT
            | Syscall::TIMER_CREATE
            | Syscall::EVENT_CREATE
            | Syscall::EVENT_SIGNAL
            | Syscall::TIMER_SET),
        ) => event::dispatch(call, frame),
        Some(
            call @ (Syscall::SCHEME_REGISTER
            | Syscall::OPEN
            | Syscall::READ
            | Syscall::WRITE
            | Syscall::CLOSE
            | Syscall::DUP
            | Syscall::FSTAT
            | Syscall::SCHEME_INFO
            | Syscall::CALL
            | Syscall::RECV
            | Syscall::SEND),
        ) => ipc::dispatch(call, frame),
        Some(call) => basic::dispatch(call, frame),
        None => Err(Errno::ENOSYS),
    }
}

/// Turn a dispatch result into the raw return value.
fn result_value(result: Result<usize, Errno>) -> u64 {
    match result {
        Ok(value) => value as isize as u64,
        Err(error) => error.to_ret() as u64,
    }
}

/// Exit the calling thread at the syscall-return boundary when its process is terminal.
///
/// A blocking syscall of a terminal process returns `EINTR` from `sched::block_current` so the
/// handler frames unwind and drop every `Arc<Process>` they hold. Doing the exit here, on the
/// last frame, frees those references through normal destructors; exiting inside the blocking
/// frame abandoned them on a dead stack (S170: `refs=2` per terminated `sshd-session`). The
/// process still never returns to user mode.
fn exit_if_terminal() {
    if crate::sched::current_thread_retiring() {
        crate::sched::exit_thread(0);
    }
}

/// Install a successful exec's entry and stack on the saved user frame.
///
/// The old image is already gone; every general register except the C8 argument register is
/// cleared so no old-pointer value leaks into the new program. C8 puts `sp0` in `rdi` and keeps
/// the same value in `rsp`.
#[cfg(target_arch = "x86_64")]
fn apply_exec_context(
    frame: &mut crate::arch::x86_64::trapframe::TrapFrame,
    context: crate::process::exec::ExecContext,
) {
    frame.rip = context.entry;
    frame.rsp = context.stack;
    frame.rflags = 0x202;
    frame.rax = 0;
    frame.rbx = 0;
    frame.rcx = 0;
    frame.rdx = 0;
    frame.rsi = 0;
    frame.rdi = context.stack;
    frame.rbp = 0;
    frame.r8 = 0;
    frame.r9 = 0;
    frame.r10 = 0;
    frame.r11 = 0;
    frame.r12 = 0;
    frame.r13 = 0;
    frame.r14 = 0;
    frame.r15 = 0;
}

/// Install a successful exec's entry and stack on the saved user frame.
///
/// C8 puts `sp0` in `x0` and keeps the same value in `sp`; every other register is cleared so no
/// old-image value leaks into the new program.
#[cfg(target_arch = "aarch64")]
fn apply_exec_context(
    frame: &mut crate::arch::aarch64::vectors::TrapFrame,
    context: crate::process::exec::ExecContext,
) {
    frame.x = [0; 31];
    frame.x[0] = context.stack;
    frame.sp = context.stack;
    frame.elr = context.entry;
    frame.spsr = 0;
    frame.esr = 0;
    frame.far = 0;
}

/// Rust side of the x86-64 `syscall` entry stub.
///
/// The assembly stub saves a TrapFrame-compatible register image, passes its address here, and
/// loads the return value from [`crate::arch::x86_64::trapframe::TrapFrame::rax`] after this
/// function returns. `syscall_return` is the last preemption point before `sysretq`.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub extern "C" fn syscall_dispatch(frame: &mut crate::arch::x86_64::trapframe::TrapFrame) {
    #[cfg(feature = "boot-modules")]
    crate::module::registers::with_user_frame(frame, syscall_dispatch_inner);
    #[cfg(not(feature = "boot-modules"))]
    syscall_dispatch_inner(frame);
}

#[cfg(target_arch = "x86_64")]
fn syscall_dispatch_inner(frame: &mut crate::arch::x86_64::trapframe::TrapFrame) {
    // B21a: the Linux trap carries the full user frame; a handler may resume the thread at a
    // different RIP/RSP. The compact `dispatch` path remains for native calls. The native fast
    // path reads only the personality bit through the per-CPU shortcut; the owning process
    // reference is resolved inside the Linux branch.
    #[cfg(target_arch = "x86_64")]
    let linux = crate::sched::with_current_thread(|thread| {
        thread.process.personality.lock().personality == Personality::Linux
    })
    .unwrap_or(false);
    #[cfg(target_arch = "x86_64")]
    if linux && let Some(caller) = process::current() {
        match linux::trap_x86_64(&caller, frame) {
            Ok(value) => frame.rax = value as u64,
            Err(error) => process::exit_process(error.to_ret() as i32),
        }
        exit_if_terminal();
        crate::arch::x86_64::syscall::deliver_signal(frame);
        crate::sched::syscall_return();
        return;
    }
    let registers = SyscallFrame {
        rax: frame.rax,
        rdi: frame.rdi,
        rsi: frame.rsi,
        rdx: frame.rdx,
        r10: frame.r10,
        r8: frame.r8,
        r9: frame.r9,
    };
    if usize::try_from(registers.rax).ok() == Some(raven_abi::signal::SIGRETURN) {
        match crate::arch::x86_64::syscall::sigreturn_frame(frame) {
            Ok(()) => crate::arch::x86_64::syscall::deliver_signal(frame),
            Err(error) => frame.rax = error.to_ret() as u64,
        }
        exit_if_terminal();
        crate::sched::syscall_return();
        return;
    }
    let mut replacement = None;
    frame.rax = result_value(dispatch(&registers, &mut replacement));
    // A blocking syscall of a terminal process unwound with `EINTR`: leave here, before a
    // signal frame or a fresh exec image is installed, so no handler frame is abandoned.
    exit_if_terminal();
    if let Some(context) = replacement {
        process::exec::finish(context, |context| apply_exec_context(frame, context));
        dtrace::context::exec_clear();
    } else {
        crate::arch::x86_64::syscall::deliver_signal(frame);
    }
    crate::sched::syscall_return();
}

/// Dispatch an aarch64 `svc #0` (ESR `EC=0x15`) and publish the result in `x0`.
///
/// For an SVC, `ELR_EL1` already holds the address of the instruction after the `svc`, so the
/// vector returns there directly; advancing it here would skip one user instruction. The caller
/// has already verified the exception class.
#[cfg(target_arch = "aarch64")]
pub fn svc_dispatch(frame: &mut crate::arch::aarch64::vectors::TrapFrame) {
    let read = |index: usize| frame.x.get(index).copied().unwrap_or(0);
    let registers = SyscallFrame {
        rax: read(8),
        rdi: read(0),
        rsi: read(1),
        rdx: read(2),
        r10: read(3),
        r8: read(4),
        r9: read(5),
    };
    if usize::try_from(registers.rax).ok() == Some(raven_abi::signal::SIGRETURN) {
        match crate::arch::aarch64::vectors::sigreturn_frame(frame) {
            Ok(()) => crate::arch::aarch64::vectors::deliver_signal(frame),
            Err(error) => {
                if let Some(slot) = frame.x.get_mut(0) {
                    *slot = error.to_ret() as u64;
                }
            }
        }
        exit_if_terminal();
        crate::sched::syscall_return();
        return;
    }
    let mut replacement = None;
    let value = result_value(dispatch(&registers, &mut replacement));
    if let Some(slot) = frame.x.get_mut(0) {
        *slot = value;
    }
    // The terminal-process exit runs on the syscall-boundary frame, after the handler has
    // unwound and released its process references (S778).
    exit_if_terminal();
    if let Some(context) = replacement {
        process::exec::finish(context, |context| apply_exec_context(frame, context));
        dtrace::context::exec_clear();
    } else {
        crate::arch::aarch64::vectors::deliver_signal(frame);
    }
    crate::sched::syscall_return();
}

#[cfg(test)]
#[path = "mod_ut.rs"]
mod tests;
