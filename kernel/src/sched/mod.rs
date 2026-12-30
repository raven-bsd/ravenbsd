// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Preemptive per-CPU scheduler.
//!
//! # Design
//!
//! Each thread has a 16 KiB kernel stack (plus an unmapped guard page) and a saved kernel stack
//! pointer. `context::switch` saves the callee-saved registers and `rsp`, installs the incoming
//! thread's CR3 (when its process differs), TSS `rsp0`, GS-relative stack pointer and current
//! thread, and returns on the incoming stack. A new thread starts at `sched_thread_start`, which
//! either calls its kernel entry function or builds an `iretq` frame for ring 3.
//!
//! Every CPU owns one [`CpuSched`]: run queue, sleep list, current thread, idle thread, slice
//! accounting and switch counter. The per-CPU `spin::Mutex` is held only for short mutations and
//! is always released before a context switch; the architecture `sync::critical` guard (which
//! transfers the per-CPU preemption depth with the thread) keeps interrupts off across the
//! switch itself.
//!
//! # Lock order
//!
//! 1. process table (`Process.handles`, `Process.address_space`)
//! 2. one per-CPU scheduler slot (`CPUS[i]`); a cross-CPU waker or thief never holds two slots
//!    at the same time
//! 3. wait queues (futex buckets)
//! 4. per-CPU sleep list (inside the same slot lock)
//!
//! The TLB-shootdown and probe mailboxes have their own interrupt-safe locks and never take a
//! scheduler slot while waiting for an acknowledgement.
//!
//! # Work stealing
//!
//! On every timer tick a CPU whose run queue is empty pops one kernel thread from another CPU.
//! User threads stay on CPU 0 in S10: they need a per-CPU TSS for ring-3 entry and that is left
//! to the follow-up SMP tickets. Kernel threads (self-tests, drivers) are fully symmetric.
//!
//! No allocation happens in the timer ISR: wakeups push pre-existing `Arc` values and the sleep
//! list only removes entries.

mod block;
pub mod context;
pub mod idle;
pub(crate) mod observe;
pub mod runqueue;
pub mod selftest;
pub mod sleep;
pub mod thread;
pub mod wait;

pub use block::block_current;

#[cfg(target_arch = "x86_64")]
#[path = "../smp/mod.rs"]
pub mod smp;
#[cfg(target_arch = "aarch64")]
#[path = "smp_shim.rs"]
pub mod smp;

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::signal::KICK_CHECK;
use spin::{Mutex as SpinMutex, MutexGuard as SpinMutexGuard};

use crate::kprintln;
use crate::process::Process;
use crate::process::status;
use crate::sync;
use crate::time;

use self::runqueue::{ThreadQueue, ThreadSleepList};
use self::thread::{PRIORITY_DEFAULT, Thread, ThreadState};

/// Timer ticks in one scheduling slice (`HZ = 1000`, so 10 ms).
pub const SLICE_TICKS: u32 = 10;
/// Sleep-list capacity reserved at init, so the syscall path never allocates under the lock.
const SLEEP_CAPACITY: usize = 128;
/// Number of per-CPU scheduler slots.
pub const MAX_CPUS: usize = smp::MAX_CPUS;

/// Scheduler state owned by one CPU.
pub struct CpuSched {
    runqueue: ThreadQueue,
    sleepers: ThreadSleepList,
    current: Option<Arc<Thread>>,
    idle: Arc<Thread>,
    need_resched: bool,
    switches: u64,
    next_token: u64,
    /// Raw `Arc<Thread>` of a dying thread whose stack is still in use until this CPU switches
    /// to the incoming thread. The incoming context publishes it to `REAP`; freeing it here
    /// would release the stack the dying thread is still executing on.
    reap_handoff: Option<usize>,
    /// Raw `Arc<Thread>` values filtered out of the run queue before the switch. The filtered
    /// thread can be the outgoing thread itself, still executing on its stack until the switch
    /// completes, so the incoming context publishes them to `REAP` after the switch.
    retire_pending: Vec<usize>,
}

impl CpuSched {
    /// Publish once after a complete queue/current update. A thread moving
    /// between the FIFO and the CPU remains runnable throughout.
    fn publish_runnable(&self, cpu: usize) {
        let running = self.current.as_ref().is_some_and(|thread| !thread.idle);
        observe::transition(
            cpu,
            self.runqueue.len().saturating_add(usize::from(running)),
        );
    }

    fn new(idle: Arc<Thread>) -> Result<Self, Errno> {
        let mut retire_pending = Vec::new();
        retire_pending
            .try_reserve_exact(raven_sched_core::MAX_THREADS)
            .map_err(|_| Errno::ENOMEM)?;
        Ok(Self {
            runqueue: ThreadQueue::new(),
            sleepers: ThreadSleepList::with_capacity(SLEEP_CAPACITY),
            current: Some(Arc::clone(&idle)),
            idle,
            need_resched: false,
            switches: 0,
            next_token: 1,
            reap_handoff: None,
            retire_pending,
        })
    }
}

/// CPU-independent scheduler data.
struct Global {
    kernel_process: Arc<Process>,
    kernel_cr3: u64,
    kernel_root_incarnation: crate::memory::root_lifecycle::RootIncarnation,
}

struct GlobalCell(UnsafeCell<Option<Global>>);

// SAFETY: `init` writes the cell once before `INITIALIZED` is published; both fields are immutable
// afterwards. `Process` and `Arc` are safe to share.
unsafe impl Sync for GlobalCell {}

static GLOBAL: GlobalCell = GlobalCell(UnsafeCell::new(None));
static CPUS: [SpinMutex<Option<CpuSched>>; MAX_CPUS] = [const { SpinMutex::new(None) }; MAX_CPUS];
static INITIALIZED: AtomicBool = AtomicBool::new(false);
/// User threads are scheduled on application processors by default. `smp_user=off` is the
/// emergency disable (bringing a machine up while a default-on failure is being fixed);
/// `smp_user=on` remains accepted as an explicit default.
static USER_SMP: AtomicBool = AtomicBool::new(true);
/// `smp-user-trace`: print the first user thread on each CPU and cross-CPU wakeups.
static USER_TRACE: AtomicBool = AtomicBool::new(false);
/// `smp-user-first`: print only the per-CPU first-user marker (quiet soak evidence).
///
/// The cross-CPU wake line is high-volume; on a shared 115200-baud console it can starve the
/// login prompt. The soak uses this flag to observe user threads on every CPU without the flood.
static USER_FIRST: AtomicBool = AtomicBool::new(false);
/// One-shot per-CPU marker for the first user thread (trace evidence only).
static USER_RAN: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// `s920-trace=1`: count current-thread resolutions on the native syscall fast path.
///
/// The counters separate the per-CPU published-pointer resolution (the donor `curthread`
/// shape) from the old slot-lock fallback and the owning `Arc` clones. They are inert unless
/// the boot command line asks for them, so a normal boot pays one relaxed load per lookup.
static S920_TRACE: AtomicU8 = AtomicU8::new(2);
static S920_SYSCALLS: AtomicU64 = AtomicU64::new(0);
static S920_FAST: AtomicU64 = AtomicU64::new(0);
static S920_SLOW: AtomicU64 = AtomicU64::new(0);
static S920_ARCS: AtomicU64 = AtomicU64::new(0);

/// One process-teardown handoff slot per CPU: the sibling that CPU was running when the
/// terminal process published `exiting`. The slot is cleared exactly once when that thread
/// leaves the CPU (switch-out) or is reaped before running again.
struct TerminalSlot {
    thread_id: AtomicU64,
    owner: AtomicUsize,
}

impl TerminalSlot {
    const fn new() -> Self {
        Self {
            thread_id: AtomicU64::new(0),
            owner: AtomicUsize::new(0),
        }
    }
}

static TERMINAL: [TerminalSlot; MAX_CPUS] = [const { TerminalSlot::new() }; MAX_CPUS];
/// Outstanding captured siblings per quiescing CPU; zero means the process is quiescent.
static TERMINAL_PENDING: [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];
/// Monotonic nanosecond stamp of the last `RLIMIT_CPU` scan (one scan per second).
static LAST_CPU_SCAN_NS: AtomicU64 = AtomicU64::new(0);
/// Set when any process installs a finite `RLIMIT_CPU` soft limit.
///
/// FreeBSD `kern_proc_setrlimit` arms `p_limco` only for a finite `p_cpulimit`; this is the
/// machine-wide arm for Raven's scheduler path. It is deliberately sticky: a forked child
/// inherits its parent's finite limit without another `setrlimit`, so clearing the flag on the
/// parent's later unlimited transition could miss a live child. Before the first finite limit
/// is installed (the common boot and the unlimited-syscall path) neither the timer nor the
/// syscall-return fallback reads the clock or visits the process table for this feature.
static CPU_LIMIT_ARMED: AtomicBool = AtomicBool::new(false);

/// Publish that a captured terminal thread has left its CPU.
fn terminal_switch_out(thread: &Thread, cpu: usize) {
    let Some(slot) = TERMINAL.get(cpu) else {
        return;
    };
    if slot.thread_id.load(Ordering::Acquire) == thread.id
        && slot.thread_id.swap(0, Ordering::AcqRel) == thread.id
    {
        let owner = slot.owner.load(Ordering::Acquire);
        if let Some(counter) = TERMINAL_PENDING.get(owner) {
            counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Publish that a captured terminal thread was reaped before it ran again.
fn terminal_retire(thread_id: u64) {
    for slot in TERMINAL.iter() {
        if slot.thread_id.load(Ordering::Acquire) == thread_id
            && slot.thread_id.swap(0, Ordering::AcqRel) == thread_id
        {
            let owner = slot.owner.load(Ordering::Acquire);
            if let Some(counter) = TERMINAL_PENDING.get(owner) {
                counter.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

/// Read the `smp_user` and `smp-user-trace` boot flags once.
fn read_user_smp_flags() {
    let cmdline = crate::memory::paging::cmdline();
    for token in cmdline.split_ascii_whitespace() {
        if token == "smp_user=on" {
            USER_SMP.store(true, Ordering::Release);
        } else if token == "smp_user=off" {
            USER_SMP.store(false, Ordering::Release);
        } else if token == "smp-user-trace" {
            USER_TRACE.store(true, Ordering::Release);
        } else if token == "smp-user-first" {
            USER_FIRST.store(true, Ordering::Release);
        }
    }
}

/// True when user threads may be scheduled on application processors.
pub fn user_smp_enabled() -> bool {
    USER_SMP.load(Ordering::Acquire)
}

/// True when the per-CPU first-user marker is enabled (`smp-user-trace` or `smp-user-first`).
fn user_first_trace() -> bool {
    USER_TRACE.load(Ordering::Acquire) || USER_FIRST.load(Ordering::Acquire)
}

/// True when the cross-CPU wake trace is enabled (`smp-user-trace` only).
fn user_wake_trace() -> bool {
    USER_TRACE.load(Ordering::Acquire)
}

/// Wait until every thread of `process` except the calling thread is off-CPU.
///
/// FreeBSD `exit1` calls `thread_single(p, SINGLE_EXIT)` and waits for `p_exitthreads == 0`
/// (`sys/kern/kern_exit.c:331`, `sys/kern/kern_thread.c:1223`); NetBSD `exit_lwps` waits for
/// `p_nlwps == 1` before `uvm_proc_exit` (`sys/kern/kern_exit.c:231`, `:619`); Illumos
/// `proc_exit` calls `exitlwps(0)` first (`usr/src/uts/common/os/exit.c:491`). Raven retires a
/// terminal-process thread in `schedule_locked`: the thread is current until it takes the
/// reschedule IPI or timer tick, then the terminal filter marks it `Dead`.
///
/// The caller must have published `process.exiting` before calling this. The per-CPU slot lock
/// serialises the terminal check and the `current` publish, so once this loop sees no sibling
/// current, no CPU can switch one in. The loop holds no scheduler lock while spinning and does
/// not yield: yielding would enqueue the exiting thread for the terminal filter to reap before
/// `teardown` runs.
///
/// On aarch64 the shootdown acknowledgement is a maskable SGI: exception entry masks `DAIF` and
/// the caller (teardown) holds a critical section, so a wait that never unmasks can never
/// acknowledge a sibling's address-space release. Each wait iteration therefore opens a bounded
/// IRQ window after the scan has dropped every scheduler slot lock. FreeBSD `kern_exit.c`
/// (`exit1`) and NetBSD `kern_exit.c` (`exit_lwps`) wait for the last LWP with interrupts
/// enabled; the window is the aarch64 equivalent, and the per-CPU slot lock keeps the terminal
/// check and the `current` publish atomic.
pub fn quiesce_process(process: &Arc<Process>) {
    let caller = current_thread().filter(|thread| Arc::ptr_eq(&thread.process, process));
    let online = smp::online_cpus();
    let owner = this_cpu();
    if crate::process::s194_trace() {
        kprintln!("s194: quiesce enter pid={} cpu={owner}", process.id);
    }
    let Some(counter) = TERMINAL_PENDING.get(owner) else {
        return;
    };
    counter.store(0, Ordering::Release);
    // Capture every sibling that is current on a CPU exactly once. The per-CPU slot lock makes
    // the `current` read and the handoff publication atomic against a switch-out; once a CPU has
    // been inspected no terminal sibling can be switched in there (the terminal filter reaps it),
    // so this scan is not repeated while waiting.
    loop {
        let mut complete = true;
        for cpu in 0..online {
            let Some(slot) = try_lock_cpu(cpu) else {
                complete = false;
                continue;
            };
            let Some(state) = slot.as_ref() else {
                continue;
            };
            let Some(current) = state.current.as_ref() else {
                continue;
            };
            if !Arc::ptr_eq(&current.process, process) {
                continue;
            }
            if caller
                .as_ref()
                .is_some_and(|caller| Arc::ptr_eq(caller, current))
            {
                continue;
            }
            let Some(terminal) = TERMINAL.get(cpu) else {
                continue;
            };
            if terminal.thread_id.load(Ordering::Acquire) == current.id {
                continue;
            }
            if terminal
                .thread_id
                .compare_exchange(0, current.id, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                terminal.owner.store(owner, Ordering::Release);
                counter.fetch_add(1, Ordering::AcqRel);
            }
        }
        if complete {
            break;
        }
    }
    let mut waited = false;
    #[cfg(target_arch = "aarch64")]
    let mut windows = 0u64;
    #[cfg(target_arch = "aarch64")]
    let mut irqs = 0u64;
    // Each captured thread clears its slot exactly once when it leaves the CPU (switch-out) or is
    // reaped before running again. Waiting on this process-owned count is the terminal handoff;
    // there is no repeat scan of online CPU slots.
    while counter.load(Ordering::Acquire) != 0 {
        waited = true;
        // No slot lock is held here. An IRQ handler may take the per-CPU slot lock itself, so the
        // window must never overlap the capture scan.
        #[cfg(target_arch = "aarch64")]
        {
            let window = IrqWindow::open();
            for _ in 0..IRQ_WINDOW_SPINS {
                core::hint::spin_loop();
            }
            irqs = irqs.saturating_add(window.close());
            windows = windows.saturating_add(1);
        }
        core::hint::spin_loop();
    }
    if waited && crate::process::s194_trace() {
        kprintln!("s194: quiesce waited pid={}", process.id);
        #[cfg(target_arch = "aarch64")]
        kprintln!(
            "s194: quiesce irq window pid={} windows={windows} irqs={irqs}",
            process.id
        );
    }
    if crate::process::s194_trace() {
        kprintln!("s194: quiesce clear pid={} waited={waited}", process.id);
    }
}

/// Retire every sibling thread before the calling thread commits a new image.
///
/// FreeBSD `pre_execve` stops the other threads with `thread_single(p, SINGLE_BOUNDARY)` and
/// upgrades the stop to `SINGLE_EXIT` once the image commit succeeds (`sys/kern/kern_exec.c`).
/// Raven publishes the per-thread `exec_retire` marker instead: the scheduler retires a runnable
/// sibling before it can run again, a blocked sibling is woken with `EINTR` so its handler
/// unwinds, and the syscall-return boundary exits it. The caller is exempt and is never marked.
///
/// The function returns only when the process has no sibling left, so the caller can release the
/// old address space without another thread executing user code or touching its pages.
pub fn quiesce_exec(process: &Arc<Process>, siblings: &[Arc<Thread>]) {
    // The exec commit gate closes thread admission before this snapshot.
    for thread in siblings {
        thread.exec_retire.store(true, Ordering::Release);
    }
    loop {
        request_reschedule_all(this_cpu());
        for thread in siblings {
            if thread.state() == ThreadState::Blocked {
                let token = thread.block_token.load(Ordering::SeqCst);
                let token = (token != 0).then_some(token);
                let _ = wake(Arc::clone(thread), token, Errno::EINTR.to_ret());
            }
        }
        // Capture and wait for every sibling that is current on a CPU. A runnable sibling is
        // retired by `retire_terminal` before it runs again; a blocked one is made runnable by
        // the wake above. The count reaches one when only the exec caller remains.
        quiesce_process(process);
        if process.threads.load(Ordering::Acquire) <= 1 {
            return;
        }
        yield_now();
    }
}

/// Bounded IRQ window for the aarch64 quiesce wait.
///
/// `open` saves `DAIF`, clears `PSTATE.I` and snapshots the IRQ counter; `close` restores the
/// exact caller mask and returns the number of interrupts taken. The spin loop in between ends
/// at translation-block boundaries, where the pending TLB SGI is delivered.
#[cfg(target_arch = "aarch64")]
struct IrqWindow {
    flags: u64,
    before: u64,
}

/// Spin iterations inside one window. Small enough to keep a wait iteration short, long enough
/// to cross a translation block with `PSTATE.I` clear.
#[cfg(target_arch = "aarch64")]
const IRQ_WINDOW_SPINS: u32 = 64;

#[cfg(target_arch = "aarch64")]
impl IrqWindow {
    fn open() -> Self {
        let before = crate::arch::aarch64::irq::count();
        let flags: u64;
        // SAFETY: DAIF is an EL1 system register; `close` restores the captured value.
        unsafe {
            core::arch::asm!(
                "mrs {flags}, daif",
                "msr daifclr, #2",
                flags = out(reg) flags,
                options(nomem, nostack, preserves_flags),
            );
        }
        Self { flags, before }
    }

    fn close(self) -> u64 {
        // SAFETY: the value was captured by `open` on this CPU.
        unsafe {
            core::arch::asm!(
                "msr daif, {flags}",
                flags = in(reg) self.flags,
                options(nomem, nostack, preserves_flags),
            );
        }
        crate::arch::aarch64::irq::count().saturating_sub(self.before)
    }
}

/// Ask every online CPU except `excluding` to reschedule.
///
/// Used by process teardown so a user thread running on another CPU observes `process.exiting` at
/// its next scheduling point instead of continuing to run user code.
pub fn request_reschedule_all(excluding: usize) {
    let online = smp::online_cpus();
    let mut cpu = 0usize;
    while cpu < online {
        if cpu != excluding {
            set_need_resched(cpu);
            smp::bringup::send_reschedule(cpu);
        }
        cpu = cpu.saturating_add(1);
    }
}

/// Initialise the scheduler and adopt the boot context as CPU 0's idle thread.
///
/// Idempotent; safe to call from both the self-test and the `/init` paths.
pub fn init() -> Result<(), Errno> {
    if INITIALIZED.load(Ordering::Acquire) {
        return Ok(());
    }
    read_user_smp_flags();
    kprintln!(
        "sched: user SMP {} (smp_user=off disables)",
        if user_smp_enabled() { "on" } else { "off" }
    );
    if !context::init_fpu() {
        return Err(Errno::EINVAL);
    }
    let kernel_process = crate::process::new_kernel_process()?;
    let kernel_cr3 = context::read_cr3();
    let kernel_root_incarnation =
        crate::memory::paging::kernel_thread_root_incarnation().ok_or(Errno::EINVAL)?;
    if crate::memory::root_lifecycle::ROOT_LIFECYCLE.registered_root(kernel_root_incarnation)
        != Some(kernel_cr3 & !0xfff)
    {
        return Err(Errno::EINVAL);
    }
    if !crate::memory::root_lifecycle::ROOT_LIFECYCLE.initialize_current(
        0,
        kernel_cr3,
        kernel_root_incarnation,
    ) {
        return Err(Errno::EINVAL);
    }
    let idle = Thread::new_idle(
        Arc::clone(&kernel_process),
        context::read_rsp(),
        kernel_cr3,
        kernel_root_incarnation,
    );
    #[cfg(feature = "boot-modules")]
    idle.module_runtime.start(crate::time::now_ns());
    // SAFETY: the scheduler has not been published yet; this is the only writer.
    unsafe {
        GLOBAL.0.get().write(Some(Global {
            kernel_process,
            kernel_cr3,
            kernel_root_incarnation,
        }));
    }
    let idle_pointer = Arc::as_ptr(&idle) as u64;
    REAP.lock()
        .try_reserve_exact(raven_sched_core::MAX_THREADS)
        .map_err(|_| Errno::ENOMEM)?;
    thread::reserve_stack_cache()?;
    *lock_cpu(0) = Some(CpuSched::new(idle)?);
    // Publish the boot context the same way `context::switch` publishes every later thread, so
    // the per-CPU shortcut resolves CPU 0 before its first switch.
    smp::percpu::set_current_thread(idle_pointer);
    smp::set_online(1);
    INITIALIZED.store(true, Ordering::Release);
    Ok(())
}

fn global() -> Option<&'static Global> {
    // SAFETY: written once by `init` before `INITIALIZED` and immutable afterwards.
    unsafe { (*GLOBAL.0.get()).as_ref() }
}

/// Kernel process used by kernel threads.
pub fn kernel_process() -> Option<Arc<Process>> {
    global().map(|global| Arc::clone(&global.kernel_process))
}

/// Kernel page-table root used by kernel threads.
pub fn kernel_cr3() -> Option<u64> {
    global().map(|global| global.kernel_cr3)
}

/// Registered lifetime incarnation of [`kernel_cr3`].
pub fn kernel_root_incarnation() -> Option<crate::memory::root_lifecycle::RootIncarnation> {
    global().map(|global| global.kernel_root_incarnation)
}

fn this_cpu() -> usize {
    smp::percpu::this_cpu()
}

fn lock_cpu(cpu: usize) -> SpinMutexGuard<'static, Option<CpuSched>> {
    let index = cpu.min(MAX_CPUS.saturating_sub(1));
    CPUS.get(index).unwrap_or(&CPUS[0]).lock()
}

/// Non-blocking per-CPU scheduler lock for the metrics-thread census.
fn try_lock_cpu(cpu: usize) -> Option<SpinMutexGuard<'static, Option<CpuSched>>> {
    let index = cpu.min(MAX_CPUS.saturating_sub(1));
    CPUS.get(index).unwrap_or(&CPUS[0]).try_lock()
}

/// Initialise the per-CPU scheduler slot for an application processor.
pub fn init_cpu(cpu: usize, idle: Arc<Thread>) -> Result<(), Errno> {
    if cpu == 0 || cpu >= MAX_CPUS {
        return Err(Errno::EINVAL);
    }
    let mut slot = lock_cpu(cpu);
    if slot.is_some() {
        return Ok(());
    }
    *slot = Some(CpuSched::new(idle)?);
    Ok(())
}

/// Allocate an idle thread (and its kernel stack) for an application processor.
pub fn new_ap_idle() -> Result<Arc<Thread>, Errno> {
    let process = kernel_process().ok_or(Errno::EINVAL)?;
    let cr3 = kernel_cr3().ok_or(Errno::EINVAL)?;
    let incarnation = kernel_root_incarnation().ok_or(Errno::EINVAL)?;
    Thread::new_idle_ap(process, cr3, incarnation)
}

/// Adopt the AP's already-running stack as its idle thread and enter the idle loop.
pub fn ap_main(cpu: usize) -> ! {
    let idle = {
        let slot = lock_cpu(cpu);
        slot.as_ref().map(|state| Arc::clone(&state.idle))
    };
    if let Some(idle) = idle {
        #[cfg(feature = "boot-modules")]
        idle.module_runtime.start(crate::time::now_ns());
        smp::percpu::set_current_thread(Arc::as_ptr(&idle) as u64);
        smp::percpu::set_kernel_rsp(idle.kernel_stack_top);
    }
    #[cfg(target_arch = "aarch64")]
    {
        // FP/SIMD traps are per-CPU (`CPACR_EL1.FPEN`); enable them before this CPU may run a
        // user thread.
        let _ = context::init_fpu();
        smp::percpu::mark_online(cpu);
        // SAFETY: the AP now has its current idle thread and per-CPU slot installed; IRQs are
        // safe to take. The BSP waits for `mark_online` before it queues any AP work.
        unsafe {
            sync::enable_interrupts();
        }
    }
    idle::run()
}

/// True when the S920 fast-path counter trace is enabled (`s920-trace=1`).
fn s920_trace() -> bool {
    match S920_TRACE.load(Ordering::Relaxed) {
        2 => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s920-trace=1");
            S920_TRACE.store(u8::from(enabled), Ordering::Release);
            enabled
        }
        value => value == 1,
    }
}

/// Count one native syscall dispatch for the S920 microbenchmark.
pub(crate) fn s920_note_syscall() {
    if s920_trace() {
        S920_SYSCALLS.fetch_add(1, Ordering::Relaxed);
    }
}

fn s920_note_fast() {
    if s920_trace() {
        S920_FAST.fetch_add(1, Ordering::Relaxed);
    }
}

fn s920_note_slow() {
    if s920_trace() {
        S920_SLOW.fetch_add(1, Ordering::Relaxed);
    }
}

fn s920_note_arc() {
    if s920_trace() {
        S920_ARCS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Print the S920 fast-path counters for `pid` at its final thread exit.
///
/// The fixed path resolves the published per-CPU pointer and never takes the CPU slot lock.
/// `arcs` counts owning clones anywhere in the syscall path; the signal-delivery return path
/// under `arch/` still owns its references and is outside this ticket's Owns. The bound is the
/// slot-lock count and a bounded number of per-CPU reads per syscall, so a restored lock-based
/// lookup fails it.
pub(crate) fn s920_trace_report(pid: u64) {
    if !s920_trace() {
        return;
    }
    let syscalls = S920_SYSCALLS.load(Ordering::Relaxed);
    let fast = S920_FAST.load(Ordering::Relaxed);
    let slow = S920_SLOW.load(Ordering::Relaxed);
    let arcs = S920_ARCS.load(Ordering::Relaxed);
    let bound = slow == 0 && fast <= syscalls.saturating_mul(16);
    kprintln!(
        "s920: trace pid={pid} syscalls={syscalls} fast_lookups={fast} slow_lookups={slow} arcs={arcs} bound={}",
        if bound { "pass" } else { "fail" }
    );
}

/// The thread pointer this CPU published in its per-CPU block at the last switch.
///
/// The scheduler stores the owning `Arc<Thread>` in [`CpuSched::current`] and the same pointer
/// in the architecture block on every switch (FreeBSD `curthread = PCPU_GET(curthread)`,
/// NetBSD `curlwp = curcpu()->ci_curlwp`). A zero value means the CPU has not switched yet.
#[inline]
fn published_current_thread(cpu: usize) -> u64 {
    #[cfg(target_arch = "x86_64")]
    let pointer = crate::arch::x86_64::ap_start::block(cpu)
        .current_thread
        .load(Ordering::Acquire);
    #[cfg(target_arch = "aarch64")]
    let pointer = crate::arch::aarch64::percpu::block(cpu)
        .current_thread
        .load(Ordering::Acquire);
    pointer
}

/// Slow fallback: resolve the current thread through the CPU slot lock.
///
/// Only reached when the CPU has not published a thread pointer yet (before the first switch).
fn lookup_current_thread_slow() -> Option<Arc<Thread>> {
    s920_note_slow();
    let slot = lock_cpu(this_cpu());
    slot.as_ref().and_then(|state| state.current.clone())
}

/// Run `f` against the current thread without taking the CPU slot lock or cloning its `Arc`.
///
/// The borrow is scoped to the call: the scheduler critical section prevents this CPU from
/// switching away while `f` runs, and the per-CPU slot's `current` field keeps the same thread
/// alive until that switch. Callers that need an owning reference use [`current_thread`].
pub fn with_current_thread<R>(f: impl FnOnce(&Thread) -> R) -> Option<R> {
    with_current_thread_inner(f, true)
}

/// Read the published current thread without falling back to the CPU-slot lock.
pub(crate) fn with_current_thread_nosleep<R>(f: impl FnOnce(&Thread) -> R) -> Option<R> {
    with_current_thread_inner(f, false)
}

fn with_current_thread_inner<R>(f: impl FnOnce(&Thread) -> R, allow_fallback: bool) -> Option<R> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    let _guard = sync::critical();
    let pointer = published_current_thread(this_cpu());
    if pointer == 0 {
        return if allow_fallback {
            lookup_current_thread_slow().map(|thread| f(&thread))
        } else {
            None
        };
    }
    s920_note_fast();
    // SAFETY: while this CPU holds the scheduler critical section it cannot switch away, and
    // the per-CPU slot keeps the same `Arc<Thread>` in `current` until the next switch. The
    // pointer is published by `context::switch` with `Release` and read with `Acquire`.
    let thread = unsafe { &*(pointer as *const Thread) };
    Some(f(thread))
}

/// The current thread on this CPU, if the scheduler has started.
pub fn current_thread() -> Option<Arc<Thread>> {
    with_current_thread(|thread| {
        s920_note_arc();
        let pointer = thread as *const Thread;
        // SAFETY: `with_current_thread` keeps the per-CPU owning reference alive for the
        // duration of the closure; the incremented count becomes a normal owning `Arc`.
        unsafe {
            Arc::increment_strong_count(pointer);
            Arc::from_raw(pointer)
        }
    })
}

/// The process owning the current thread.
pub fn current_process() -> Option<Arc<Process>> {
    with_current_thread(|thread| {
        s920_note_arc();
        Arc::clone(&thread.process)
    })
}

/// True when a thread must leave the scheduler for good: its process is terminal, or an exec
/// in the same process retired it.
fn thread_retiring(thread: &Thread) -> bool {
    thread.process.exiting.load(Ordering::Acquire) || thread.exec_retire.load(Ordering::Acquire)
}

/// True for a terminal process or a sibling retired by exec.
///
/// The exec caller never carries the marker; every sibling does, and the syscall-return
/// boundary exits it after its handler frames have unwound.
pub fn current_thread_retiring() -> bool {
    with_current_thread(thread_retiring).unwrap_or(false)
}

/// True once [`init`] published the scheduler.
#[cfg_attr(target_arch = "x86_64", allow(dead_code))] // The aarch64 IRQ path checks it directly.
pub fn initialized() -> bool {
    INITIALIZED.load(Ordering::Acquire)
}

/// Put a ready thread on the best CPU's queue; false when the queue is full.
pub fn enqueue(thread: Arc<Thread>) -> bool {
    if !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    // User threads spread across the online CPUs by default; `smp_user=off` is the emergency
    // disable that keeps them on the boot processor. Both architectures now have a per-CPU
    // EL0/syscall path and per-thread FP/SIMD state, so aarch64 user threads follow the same
    // policy. Kernel threads stay local.
    let cpu = if thread.user {
        if user_smp_enabled() {
            pick_user_cpu()
        } else {
            0
        }
    } else {
        this_cpu()
    };
    enqueue_on(cpu, thread)
}

/// Select-CPU policy for a new user thread: round-robin across the online CPUs.
///
/// Round-robin spreads the first threads of a process across every core, which is what the S75
/// soak measures. A load-aware policy can replace it once a real affinity API exists.
fn pick_user_cpu() -> usize {
    let online = smp::online_cpus();
    static NEXT_USER_CPU: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT_USER_CPU.fetch_add(1, Ordering::Relaxed);
    next.checked_rem(online).unwrap_or(0)
}

fn enqueue_on(cpu: usize, thread: Arc<Thread>) -> bool {
    let _guard = sync::critical();
    let mut slot = lock_cpu(cpu);
    let Some(state) = slot.as_mut() else {
        return false;
    };
    if state
        .runqueue
        .push_back(thread.effective_priority(), Arc::clone(&thread))
        .is_err()
    {
        return false;
    }
    thread.set_state(ThreadState::Ready);
    thread
        .last_cpu
        .store(u32::try_from(cpu).unwrap_or(u32::MAX), Ordering::Release);
    state.publish_runnable(cpu);
    thread.process.thread_started();
    state.need_resched = true;
    drop(slot);
    if cpu != this_cpu() {
        smp::bringup::send_reschedule(cpu);
    }
    true
}

/// Spawn a kernel thread at `entry`.
pub fn spawn_kernel(name: &str, entry: fn()) -> Result<Arc<Thread>, Errno> {
    let thread = new_kernel_thread(name, entry)?;
    if !enqueue(Arc::clone(&thread)) {
        return Err(Errno::EAGAIN);
    }
    Ok(thread)
}

/// Spawn a kernel thread directly on `cpu` (the SMP self-test uses this to place one worker per
/// CPU before the scheduler starts).
pub fn spawn_kernel_on(cpu: usize, name: &str, entry: fn()) -> Result<Arc<Thread>, Errno> {
    if cpu >= smp::online_cpus() {
        return Err(Errno::EINVAL);
    }
    let thread = new_kernel_thread(name, entry)?;
    thread.pinned.store(true, Ordering::Release);
    if !enqueue_on(cpu, Arc::clone(&thread)) {
        return Err(Errno::EAGAIN);
    }
    Ok(thread)
}

/// Spawn a pinned kernel thread used by selftests on an opaque selftest root token.
///
/// Callers cannot pass a raw root address: the token is constructible only by the memory
/// selftest subtree from a live root lease, and the thread retains that lease until its first
/// scheduler selection publishes the incoming root. Every later activation is validated by the
/// root lifetime protocol, which refuses stale or retiring roots fail-closed. Kernel code and
/// data remain mapped through the shared kernel half, so the selftest thread never touches user
/// mappings unless it opts in.
pub(crate) fn spawn_selftest_kernel_on_root(
    cpu: usize,
    name: &str,
    entry: fn(),
    root: crate::memory::selftest_roots::SelftestRoot,
) -> Result<Arc<Thread>, Errno> {
    if cpu >= smp::online_cpus() {
        return Err(Errno::EINVAL);
    }
    let root_address = root.root();
    let incarnation = root.incarnation();
    if root_address == 0
        || !root_address.is_multiple_of(0x1000)
        || !crate::memory::root_lifecycle::ROOT_LIFECYCLE
            .validate_active_binding(root_address, incarnation)
    {
        return Err(Errno::EINVAL);
    }
    let lease = root.into_lease();
    let process = kernel_process().ok_or(Errno::EINVAL)?;
    let thread = Thread::new_kernel(
        String::from(name),
        process,
        entry,
        root_address,
        incarnation,
        PRIORITY_DEFAULT,
    )?;
    thread.attach_root_lease(lease);
    thread.pinned.store(true, Ordering::Release);
    if !enqueue_on(cpu, Arc::clone(&thread)) {
        return Err(Errno::EAGAIN);
    }
    Ok(thread)
}

fn new_kernel_thread(name: &str, entry: fn()) -> Result<Arc<Thread>, Errno> {
    let (process, cr3, incarnation) = {
        let global = global().ok_or(Errno::EINVAL)?;
        (
            Arc::clone(&global.kernel_process),
            global.kernel_cr3,
            global.kernel_root_incarnation,
        )
    };
    Thread::new_kernel(
        String::from(name),
        process,
        entry,
        cr3,
        incarnation,
        PRIORITY_DEFAULT,
    )
}

/// Create a ring-3 thread in `process`, without enqueueing it.
pub fn new_user_thread(
    process: &Arc<Process>,
    entry: u64,
    stack_top: u64,
    arg: u64,
) -> Result<Arc<Thread>, Errno> {
    let (cr3, incarnation) = process
        .address_space
        .lock()
        .as_ref()
        .map(|address_space| (address_space.root().0, address_space.root_incarnation()))
        .ok_or(Errno::EINVAL)?;
    let name = format!("{}-thread", process.id);
    let priority = crate::process::priority::nice_to_priority(process.nice());
    let thread = Thread::new_user(
        name,
        Arc::clone(process),
        entry,
        stack_top,
        arg,
        cr3,
        incarnation,
        priority,
    )?;
    process.register_thread(&thread);
    Ok(thread)
}

/// Start the scheduler with `thread` as the first runnable user thread.
pub fn start_user(thread: Arc<Thread>) -> ! {
    #[cfg(target_arch = "x86_64")]
    {
        // `syscall::init` installs the legacy single-CPU GS block; restore the real one and drop
        // the temporary null-page mapping that made the GS window fault-free.
        smp::percpu::install_bsp_gs();
        crate::arch::x86_64::ap_start::remove_null_page();
    }
    if !enqueue(thread) {
        kprintln!("sched: initial thread queue is full");
        crate::boot::exit_qemu(0x11);
    }
    start()
}

/// Become CPU 0's idle thread and run the best ready thread.
pub fn start() -> ! {
    if !INITIALIZED.load(Ordering::Acquire) {
        kprintln!("sched: not initialised");
        crate::boot::exit_qemu(0x11);
    }
    #[cfg(target_arch = "x86_64")]
    {
        smp::percpu::install_bsp_gs();
        crate::arch::x86_64::ap_start::remove_null_page();
    }
    let cpus = smp::online_cpus();
    kprintln!(
        "sched: running ({} {}, slice 10 ms)",
        cpus,
        if cpus == 1 { "cpu" } else { "cpus" }
    );
    {
        let _guard = sync::critical();
        schedule_locked(SwitchReason::Involuntary);
    }
    idle::run()
}

/// True when a terminal user thread still owns kernel handler frames that must unwind.
///
/// A thread preempted in user mode has neither a syscall FPU save marker nor a block token and
/// is reaped directly. A blocked syscall or page-fault handler owns kernel frames above
/// `block_current`; it must resume to unwind them and release every object reference and pager
/// operation.
fn parked_in_kernel(thread: &Thread) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        // `fpu_saved` covers a preempted syscall; `block_token` covers a user fault waiting on
        // pager I/O, where the user FPU state was already saved by the context switch.
        thread.user
            && (thread.fpu_saved.load(Ordering::Acquire)
                || thread.block_token.load(Ordering::SeqCst) != 0)
    }
    #[cfg(target_arch = "aarch64")]
    {
        // A voluntary yield inside an SVC can still own the old image,
        // even after a nested IPC wait has consumed its block token.
        thread.user
            && (thread.svc_enter_ns.load(Ordering::Acquire) != 0
                || thread.block_token.load(Ordering::SeqCst) != 0)
    }
}

/// Reap a runnable thread of a terminal process before it is switched in.
///
/// Called under the per-CPU slot lock from both `schedule_locked` and `exit_thread`. It performs
/// the parts of `exit_thread` that the abandoned sibling would otherwise never run: state, process
/// thread accounting, timeout/futex/donation registration and the deferred stack reap. Returns the
/// next runnable thread (possibly the idle thread).
fn retire_terminal(mut next: Arc<Thread>, state: &mut CpuSched, cpu: usize) -> Arc<Thread> {
    loop {
        if next.idle || !thread_retiring(&next) {
            return next;
        }
        // A terminal user thread that is parked in a syscall or page-fault handler still owns
        // the handler frames above `block_current`/`sleep_until`, including their
        // `Arc<Process>` caller. Reaping it frees that stack without running its destructors and
        // leaks references or abandons a pager operation (S170: `refs=2` per killed
        // `sshd-session`). Return it so it resumes, unwinds through the handler and exits at
        // the syscall-return or exception-return boundary; `begin_block` refuses a new block
        // meanwhile. A thread preempted in user mode has no kernel frame and is still reaped
        // here, so it can never run user code again.
        if parked_in_kernel(&next) {
            // The unwinding thread has only kernel frames left, and the exiting process's user
            // frames may be released by the concurrent teardown. Run it on the kernel page
            // tables: a user access then fails closed through the usercopy fixup instead of
            // touching released frames.
            if let (Some(root), Some(incarnation)) = (kernel_cr3(), kernel_root_incarnation()) {
                next.set_root(root, incarnation);
            }
            return next;
        }
        terminal_retire(next.id);
        next.set_state(ThreadState::Dead);
        // The woken terminal-process thread never runs its own exit path, so remove its timeout
        // sleeper entry here as well as in `exit_thread`; otherwise the entry keeps an
        // `Arc<Thread>` until its deadline. The current CPU's list is under this slot; the other
        // CPUs are scanned without reacquiring it. The global futex queues are also not
        // process-owned: a wait entry enqueued after the process-exit sweep would otherwise keep
        // the dead Thread.
        let _ = state
            .sleepers
            .remove_where(|(thread, _, _)| thread.id == next.id);
        cancel_thread_sleepers_except(next.id, cpu);
        crate::syscall::futex::remove_thread(next.id);
        // The donation graph and the thread-exit decrement are the parts of `exit_thread` a
        // filtered sibling would otherwise never run. Do not touch `Process::threads_live` here:
        // the signal path (`Process::kick_threads`) holds that lock across `sched::wake`, which
        // takes this slot lock, so slot -> threads_live would invert the order and deadlock.
        // The weak live-list entry is dropped with the Process on reap and skipped by
        // `kick_threads` once the Thread is gone.
        crate::sync::unregister_thread(next.tid);
        let _ = next.process.thread_exited();
        state.retire_pending.push(Arc::into_raw(next) as usize);
        next = match state.runqueue.pop_front() {
            Some(next) => next,
            None => Arc::clone(&state.idle),
        };
    }
}

/// Why the outgoing thread left the CPU.
///
/// Mirrors FreeBSD `mi_switch`'s `SW_VOL`/`SW_INVOL` choice: a thread that blocks or yields is
/// voluntary, a thread the timer/IPI preempts is involuntary. The counters are per process, the
/// same accounting NetBSD keeps in `l_ru.ru_nvcsw`/`l_ru.ru_nivcsw` and rolls up on read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwitchReason {
    Voluntary,
    Involuntary,
}

/// Pick the next thread on this CPU and switch to it.
///
/// Must be called inside a critical section. The per-CPU slot lock is released before the switch;
/// the caller's critical guard stays live on the outgoing stack (and its depth is transferred to
/// the incoming thread by `context::switch`).
fn schedule_locked(reason: SwitchReason) {
    let cpu = this_cpu();
    let mut first_user: Option<(usize, u64, u32)> = None;
    let (from, to) = {
        let mut slot = lock_cpu(cpu);
        let Some(state) = slot.as_mut() else {
            return;
        };
        let Some(current) = state.current.clone() else {
            return;
        };

        if !current.idle && current.state() == ThreadState::Running {
            // K527: enqueue before publishing `Ready`. A runnable thread must own a queue slot;
            // under the MAX_THREADS bound this cannot fail. If it ever does, stay on the thread
            // in `Running` rather than dropping a runnable thread.
            if state
                .runqueue
                .push_back(current.effective_priority(), Arc::clone(&current))
                .is_err()
            {
                state.need_resched = false;
                return;
            }
            current.set_state(ThreadState::Ready);
        }
        state.need_resched = false;
        // A terminal process must never run user code again: drop every runnable thread that
        // belongs to one before picking the next thread.
        let next = match state.runqueue.pop_front() {
            Some(next) => next,
            None => Arc::clone(&state.idle),
        };
        let next = retire_terminal(next, state, cpu);
        if Arc::ptr_eq(&next, &current) {
            current.set_state(ThreadState::Running);
            state.publish_runnable(cpu);
            return;
        }
        if !current.idle {
            let counter = match reason {
                SwitchReason::Voluntary => &current.process.usage.nvcsw,
                SwitchReason::Involuntary => &current.process.usage.nivcsw,
            };
            counter.fetch_add(1, Ordering::AcqRel);
        }
        next.set_state(ThreadState::Running);
        next.slice_ticks.store(SLICE_TICKS, Ordering::Relaxed);
        next.last_cpu
            .store(u32::try_from(cpu).unwrap_or(u32::MAX), Ordering::Release);
        let first_run = next.user
            && user_first_trace()
            && USER_RAN
                .get(cpu)
                .is_some_and(|flag| !flag.swap(true, Ordering::AcqRel));
        if first_run {
            first_user = Some((cpu, next.process.id, next.tid));
        }
        state.switches = state.switches.saturating_add(1);
        let to = Arc::as_ptr(&next);
        // Represent the handoff before the terminal handoff counter can reach zero: the
        // outgoing hardware root remains current until context::switch completes it.
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.begin_handoff(
            cpu,
            next.cr3(),
            next.root_incarnation(),
        );
        next.release_root_lease();
        state.current = Some(next);
        state.publish_runnable(cpu);
        terminal_switch_out(&current, cpu);
        (current, to)
    };

    crate::memory::root_lifecycle::switch_pause(
        crate::memory::root_lifecycle::SwitchStage::AfterTerminalHandoff,
        cpu,
    );
    if let Some((cpu, pid, tid)) = first_user {
        kprintln!("smp-user: cpu {cpu} first user thread pid={pid} tid={tid}");
    }
    // Park the outgoing self-reference in the Thread itself. A terminal-process filter can remove
    // this thread from the run queue and free its stack without ever resuming this frame; an
    // owning `Arc` local here would then be abandoned and keep the dead Thread alive forever. The
    // parked reference is taken back on resume, or dropped by `reap_dead` for a reaped thread.
    // Measure real switches only, including yields inside a syscall. Keep the
    // stamp on the outgoing stack so a different CPU can resume this thread.
    // On AArch64, return-to-user work can preempt after the dispatcher
    // has cleared the observable syscall number.
    #[cfg(target_arch = "aarch64")]
    let in_syscall = from.svc_enter_ns.load(Ordering::Relaxed) != 0;
    #[cfg(target_arch = "x86_64")]
    let in_syscall =
        from.observed_syscall.load(Ordering::Relaxed) != raven_abi::observe::NO_WAIT_SYSCALL;
    let switched_at = in_syscall.then(time::now_ns);
    let from_raw = Arc::into_raw(from);
    let from_ptr = from_raw as *const Thread;
    // SAFETY: `from_raw` owns the Thread; while this frame is switched out no other context clears
    // this thread's `parked` field (the terminal filter hands the thread to the reaper, which is
    // the only other reader/writer).
    unsafe {
        (*from_ptr)
            .parked
            .store(from_raw as usize, Ordering::Release);
    }
    // SAFETY: the critical section is live. `from_ptr` is kept alive by its parked self-reference;
    // `to` is kept alive by `state.current` (the incoming thread is running and cannot be freed).
    unsafe {
        context::switch(&*from_ptr, &*to);
    }
    // Resumed: reclaim the self-reference parked above. A filter-reaped thread never reaches this
    // point; `reap_dead` takes the parked reference instead.
    // SAFETY: `from_ptr` is kept alive by the self-reference stored above, and no other context
    // clears the field while this frame is switched out.
    let parked = unsafe { (*from_ptr).parked.swap(0, Ordering::AcqRel) };
    debug_assert_eq!(parked, from_raw as usize);
    // SAFETY: `parked` is the owning reference stored by this frame before the switch.
    let resumed = unsafe { Arc::from_raw(parked as *const Thread) };
    if let Some(start) = switched_at {
        resumed
            .syscall_off_cpu_ns
            .fetch_add(time::now_ns().saturating_sub(start), Ordering::Relaxed);
    }
    drop(resumed);
    // Resumed on the incoming thread's stack: the outgoing stack is not this one, so the handoff
    // and any deferred dead stacks can be published and freed here.
    publish_reap_handoff();
    reap_dead();
}

/// Timer tick: wake this CPU's expired sleepers, account the slice and steal work when idle.
pub fn tick(timer_from_user: Option<bool>) {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    crate::sched::smp::percpu::note_irq();
    let cpu = this_cpu();
    let _guard = sync::critical();
    let now = time::now_ns();
    if cpu == 0 {
        crate::log::notify_followers();
    }
    loop {
        let entry = {
            let mut slot = lock_cpu(cpu);
            let Some(state) = slot.as_mut() else {
                return;
            };
            state.sleepers.pop_expired(now)
        };
        let Some((thread, token, status)) = entry else {
            break;
        };
        wake(thread, Some(token), status);
    }

    let expired_with_work = {
        let mut slot = lock_cpu(cpu);
        let Some(state) = slot.as_mut() else {
            return;
        };
        let Some(current) = state.current.clone() else {
            return;
        };
        if let Some(from_user) = timer_from_user {
            observe::tick(cpu, now, from_user, current.idle);
        }
        let remaining = current.slice_ticks.load(Ordering::Relaxed);
        if remaining > 1 {
            current
                .slice_ticks
                .store(remaining.saturating_sub(1), Ordering::Relaxed);
            false
        } else {
            current.slice_ticks.store(SLICE_TICKS, Ordering::Relaxed);
            !state.runqueue.is_empty()
        }
    };
    if expired_with_work {
        set_need_resched(cpu);
    }

    let empty = {
        let slot = lock_cpu(cpu);
        slot.as_ref().is_some_and(|state| state.runqueue.is_empty())
    };
    if empty {
        let _ = try_steal(cpu);
    }
}

/// Return-from-interrupt hook called by the timer and reschedule-IPI stubs.
#[cfg(target_arch = "x86_64")]
pub fn timer_return(from_user: bool) {
    if !from_user || !sync::preemption_enabled() {
        return;
    }
    preempt_if_needed();
}

/// Return-to-user hook called after a syscall.
///
/// x86-64 calls it before `sysretq`; aarch64 calls it from `svc_dispatch` before the vector
/// restores the EL0 frame. A switch here is safe on both: the trap frame lives on the current
/// thread's kernel stack, which the context switch preserves.
pub fn syscall_return() {
    // A terminal process or exec-retired sibling must never reach `sysret`/`eret`: close the
    // window between the dispatch-boundary check and this return, so the thread exits on the
    // syscall frame that still owns its handler references.
    if current_thread_retiring() {
        exit_thread(0);
    }
    cpu_limit_scan();
    if !sync::preemption_enabled() {
        return;
    }
    preempt_if_needed();
}

/// Arm the timer-based `RLIMIT_CPU` enforcement after a finite soft limit is installed.
pub fn arm_cpu_limit() {
    CPU_LIMIT_ARMED.store(true, Ordering::Release);
}

/// Classify the current user process's `RLIMIT_CPU` use against its limits.
///
/// The timer return path calls this from the current process's user-return boundary. Only the
/// running process is examined: CPU time accrues only while a process runs, so an armed child
/// is checked on whichever CPU it occupies without a per-process timer wheel. `live` is the
/// user interval that has not yet been folded into `user_ns` (x86 accounts it at the next
/// switch; aarch64 accounts it at exception entry, so its `user_enter_ns` is zero here).
pub fn cpu_limit_due(now: u64) -> status::CpuLimitAction {
    if !CPU_LIMIT_ARMED.load(Ordering::Acquire) {
        return status::CpuLimitAction::None;
    }
    with_current_thread(|thread| {
        if !thread.user {
            return status::CpuLimitAction::None;
        }
        let process = &thread.process;
        let (soft, hard) = {
            let limits = process.limits.lock();
            match limits.get(status::RLIMIT_CPU) {
                Some(limit) => (limit.cur, limit.max),
                None => return status::CpuLimitAction::None,
            }
        };
        if soft == status::RLIM_INFINITY && hard == status::RLIM_INFINITY {
            return status::CpuLimitAction::None;
        }
        let start = thread.user_enter_ns.load(Ordering::Acquire);
        let live = if start == 0 {
            0
        } else {
            now.saturating_sub(start)
        };
        let used = process
            .user_ns
            .load(Ordering::Acquire)
            .saturating_add(process.system_ns.load(Ordering::Acquire))
            .saturating_add(live);
        let action = status::cpu_limit_action(used, soft, hard);
        if action == status::CpuLimitAction::Signal
            && let Some(limit) = process.limits.lock().get_mut(status::RLIMIT_CPU)
            && limit.cur < limit.max
        {
            // NetBSD raises the soft limit by five seconds after the signal; keep the hard limit
            // untouched so the next hard crossing still kills.
            limit.cur = limit.cur.saturating_add(5);
        }
        action
    })
    .unwrap_or(status::CpuLimitAction::None)
}

/// Enforce finite `RLIMIT_CPU` values once per second at the syscall user-return boundary.
///
/// NetBSD `sys/kern/kern_synch.c::schedcpu` checks every process once a second: over the soft
/// limit it queues `SIGXCPU` and moves the soft limit forward, and at the hard limit it kills the
/// process. The scan runs in process context (it allocates and may terminate another process),
/// never from the timer ISR. Any process's syscall return drives the clock, so a CPU-bound
/// process is still reaped even when it never makes a syscall itself.
fn cpu_limit_scan() {
    if !INITIALIZED.load(Ordering::Acquire) || !CPU_LIMIT_ARMED.load(Ordering::Acquire) {
        return;
    }
    let now = time::now_ns();
    let last = LAST_CPU_SCAN_NS.load(Ordering::Acquire);
    if now.saturating_sub(last) < 1_000_000_000 {
        return;
    }
    if LAST_CPU_SCAN_NS
        .compare_exchange(last, now, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let current = current_thread();
    for process in crate::process::processes() {
        let (soft, hard) = {
            let limits = process.limits.lock();
            match limits.get(status::RLIMIT_CPU) {
                Some(limit) => (limit.cur, limit.max),
                None => continue,
            }
        };
        if soft == status::RLIM_INFINITY && hard == status::RLIM_INFINITY {
            continue;
        }
        let used = process
            .user_ns
            .load(Ordering::Acquire)
            .saturating_add(process.system_ns.load(Ordering::Acquire));
        match status::cpu_limit_action(used, soft, hard) {
            status::CpuLimitAction::None => {}
            status::CpuLimitAction::Signal => {
                // NetBSD raises the soft limit by five seconds after the signal; keep the
                // hard limit untouched so the next hard crossing still kills.
                if let Some(limit) = process.limits.lock().get_mut(status::RLIMIT_CPU)
                    && limit.cur < limit.max
                {
                    limit.cur = limit.cur.saturating_add(5);
                }
                process.queue_signal(status::SIGXCPU, 0);
            }
            status::CpuLimitAction::Kill => {
                let code = (status::SIGKILL as i32).wrapping_neg();
                if current
                    .as_ref()
                    .is_some_and(|thread| Arc::ptr_eq(&thread.process, &process))
                {
                    crate::process::exit_process(code);
                }
                let _ = crate::process::terminate(&process, code);
            }
        }
    }
}

/// Return from a reschedule IPI.
#[cfg(target_arch = "x86_64")]
pub fn ipi_return(from_user: bool) {
    timer_return(from_user);
}

fn preempt_if_needed() {
    if !need_resched() {
        return;
    }
    let _guard = sync::critical();
    schedule_locked(SwitchReason::Involuntary);
}

/// True when a reschedule was requested on this CPU.
pub fn need_resched() -> bool {
    if !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    let _guard = sync::critical();
    let slot = lock_cpu(this_cpu());
    slot.as_ref().is_some_and(|state| state.need_resched)
}

fn set_need_resched(cpu: usize) {
    let mut slot = lock_cpu(cpu);
    if let Some(state) = slot.as_mut() {
        state.need_resched = true;
    }
}

/// `YIELD`: move to the back of the priority FIFO.
pub fn yield_now() {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    let _guard = sync::critical();
    schedule_locked(SwitchReason::Voluntary);
}

/// Sleep until the monotonic `deadline`; returns 0 or `-ETIMEDOUT`.
/// Clear the process-level diagnostic token if it still names this thread's block.
///
/// A process can have several blocked threads; comparing before clearing keeps another
/// thread's more recent token intact. Single-threaded servers then read `wait_object != 0` as
/// "currently blocked" (K391 diagnostic).
fn note_unblock(current: &Thread) {
    current
        .process
        .wake_last_cpu
        .store(u32::MAX, Ordering::Relaxed);
    let token = current.block_token.load(Ordering::SeqCst);
    let _ = current.process.wait_object.compare_exchange(
        token,
        0,
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
}

/// Serialise the `(state, pending_wake)` handshake against a concurrent wake.
///
/// Held only for the read-modify sequence, never across `schedule_locked`.
fn lock_block(thread: &Thread) -> BlockLockGuard<'_> {
    while thread.block_lock.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    BlockLockGuard(&thread.block_lock)
}

struct BlockLockGuard<'a>(&'a core::sync::atomic::AtomicBool);

impl Drop for BlockLockGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub fn sleep_until(deadline: u64) -> isize {
    if !INITIALIZED.load(Ordering::Acquire) {
        return 0;
    }
    let cpu = this_cpu();
    let _guard = sync::critical();
    let (current, token) = {
        let mut slot = lock_cpu(cpu);
        let Some(state) = slot.as_mut() else {
            return 0;
        };
        let Some(current) = state.current.clone().filter(|thread| !thread.idle) else {
            return 0;
        };
        if deadline <= time::now_ns() {
            return 0;
        }
        let token = state.next_token;
        state.next_token = token.wrapping_add(1);
        if token == 0 {
            state.next_token = 1;
        }
        state
            .sleepers
            .insert(deadline, (Arc::clone(&current), token, 0));
        (current, token)
    };
    let block = lock_block(&current);
    current.block_token.store(token, Ordering::SeqCst);
    current.pending_wake.store(false, Ordering::SeqCst);
    current.wake_status.store(0, Ordering::SeqCst);
    if kick_pending(&current) {
        cancel_sleep(token);
        current.set_state(ThreadState::Running);
        return Errno::EINTR.to_ret();
    }
    current.interruptible.store(true, Ordering::SeqCst);
    current.set_state(ThreadState::Blocked);
    current.process.wait_object.store(
        current.block_token.load(Ordering::SeqCst),
        Ordering::Relaxed,
    );
    if current.pending_wake.swap(false, Ordering::SeqCst) {
        cancel_sleep(token);
        current.set_state(ThreadState::Running);
        note_unblock(&current);
        current.interruptible.store(false, Ordering::SeqCst);
        return current.wake_status.load(Ordering::SeqCst) as isize;
    }
    if kick_pending(&current) {
        cancel_sleep(token);
        current.set_state(ThreadState::Running);
        note_unblock(&current);
        current.interruptible.store(false, Ordering::SeqCst);
        return Errno::EINTR.to_ret();
    }
    drop(block);
    // The blocked frame must not own an `Arc<Thread>` across the switch. A terminal-process
    // filter can reap this thread without resuming it, and every Arc local left on the abandoned
    // stack can never be dropped. The scheduler keeps the thread alive through the parked
    // self-reference and the wait-queue/sleeper entries; re-fetch it after resuming.
    drop(current);
    schedule_locked(SwitchReason::Voluntary);
    let Some(current) = current_thread() else {
        return 0;
    };
    // A woken thread of a terminal process or an exec-retired sibling must not return to user
    // mode and must not exit on this abandoned frame either: the syscall handler above still owns
    // its `Arc<Process>` caller, and a dead stack is freed without running destructors (S170: one
    // surviving `caller` per terminated blocked thread, `refs=2`). Return an interruption so the
    // handler unwinds to the syscall-return boundary, which drops those references and exits the
    // thread there (FreeBSD `exit1`/`thread_single(SINGLE_EXIT)` stops siblings through their
    // syscall return, never by abandoning the frame).
    if thread_retiring(&current) {
        drop(current);
        return Errno::EINTR.to_ret();
    }
    note_unblock(&current);
    current.interruptible.store(false, Ordering::SeqCst);
    if kick_pending(&current) {
        return Errno::EINTR.to_ret();
    }
    current.wake_status.load(Ordering::SeqCst) as isize
}

/// Remove a sleep-list entry that was registered but not consumed.
///
/// The caller already holds the scheduler critical section (`sleep_until`).
fn cancel_sleep(token: u64) {
    let mut slot = lock_cpu(this_cpu());
    if let Some(state) = slot.as_mut() {
        let _ = state
            .sleepers
            .remove_where(|(_, entry_token, _)| *entry_token == token);
    }
}

/// Wake every sleeper owned by `process_id` on every CPU (process teardown).
///
/// `NANOSLEEP` and futex timeouts keep an `Arc<Thread>` in the per-CPU sleep list. A process
/// terminated while one of its threads sleeps would otherwise retain the thread and its process
/// until the deadline. FreeBSD `kern_sleepq.c`/`kern_timeout.c` abort a process's sleepers at
/// exit; NetBSD `kern_sleepq.c` does the same.
pub fn cancel_process_sleepers(process_id: u64) {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    for cpu in 0..smp::online_cpus() {
        for _ in 0..raven_sched_core::MAX_THREADS {
            let victim = {
                let mut slot = lock_cpu(cpu);
                slot.as_mut().and_then(|state| {
                    state
                        .sleepers
                        .remove_where(|(thread, _, _)| thread.process.id == process_id)
                })
            };
            let Some((thread, token, _)) = victim else {
                break;
            };
            let _ = wake(thread, Some(token), Errno::EIO.to_ret());
        }
    }
}

/// Remove an exiting thread from every per-CPU timeout sleeper list.
///
/// The donor removes a woken sleeper before the thread runs (NetBSD `sleepq_remove`,
/// FreeBSD `sleepq_abort`/`thread_unlink`). Raven removes the entry in the blocked caller's
/// `end_block`; a terminal process leaves through the syscall boundary instead, so a woken
/// handler that never reaches `end_block` would keep the entry (and its `Arc<Thread>`) until
/// its deadline and keep the dead Thread and its Process alive. Exit removes it explicitly; the
/// scan is bounded by the online CPU count and the queued sleeper count.
fn cancel_thread_sleepers(thread_id: u64) {
    let _guard = sync::critical();
    for cpu in 0..smp::online_cpus() {
        let mut slot = lock_cpu(cpu);
        if let Some(state) = slot.as_mut() {
            let _ = state
                .sleepers
                .remove_where(|(thread, _, _)| thread.id == thread_id);
        }
    }
}

/// Remove `thread_id` from every CPU's sleeper list except `skip`.
///
/// The caller holds `skip`'s slot lock (the scheduler terminal filter removes that list directly
/// before calling here). It must never wait for another CPU's slot: two terminal filters holding
/// their own slots and waiting for each other form a cross-CPU cycle (the S194 K445 hang), and the
/// exiting process's own `cancel_process_sleepers` sweep is waiting on one of those slots. A busy
/// CPU is skipped; its terminal filter removes the entry when it schedules, and the process sweep
/// retries with the caller holding no slot.
fn cancel_thread_sleepers_except(thread_id: u64, skip: usize) {
    for cpu in 0..smp::online_cpus() {
        if cpu == skip {
            continue;
        }
        let Some(mut slot) = try_lock_cpu(cpu) else {
            continue;
        };
        if let Some(state) = slot.as_mut() {
            let _ = state
                .sleepers
                .remove_where(|(thread, _, _)| thread.id == thread_id);
        }
    }
}

/// Start a blocking operation and return its wake token.
///
/// The caller then optionally registers a timeout with [`add_sleep`], publishes a waiter, and
/// calls [`block_current`]. [`end_block`] clears the token and any stale timeout entry.
#[allow(dead_code)] // Blocking primitives are consumed by the syscall/futex path (x86-64 today, S14c on aarch64).
pub fn begin_block() -> Result<u64, Errno> {
    begin_block_inner(false)
}

/// Start a blocking operation whose wait honours `THREAD_KICK`/`-EINTR`.
pub fn begin_block_interruptible() -> Result<u64, Errno> {
    begin_block_inner(true)
}

fn begin_block_inner(interruptible: bool) -> Result<u64, Errno> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return Err(Errno::EINVAL);
    }
    let _guard = sync::critical();
    let mut slot = lock_cpu(this_cpu());
    let Some(state) = slot.as_mut() else {
        return Err(Errno::ESRCH);
    };
    let current = state.current.clone().ok_or(Errno::ESRCH)?;
    // A terminal process or an exec-retired sibling must not start another blocking operation. A
    // woken handler is unwinding to the syscall boundary so its frame references are dropped and
    // the address space is released only after this thread leaves the CPU; re-blocking would
    // strand it off-CPU on freed state. Report the block as interrupted so the handler returns.
    if thread_retiring(&current) {
        return Err(Errno::EINTR);
    }
    let token = state.next_token;
    state.next_token = token.wrapping_add(1);
    if token == 0 {
        state.next_token = 1;
    }
    current.block_token.store(token, Ordering::SeqCst);
    current.pending_wake.store(false, Ordering::SeqCst);
    current.wake_status.store(0, Ordering::SeqCst);
    current.interruptible.store(interruptible, Ordering::SeqCst);
    Ok(token)
}

/// Internal sticky reason: a caught signal was delivered on a syscall return after the mask
/// changed, and its interruption is still owed to the next interruptible wait.
///
/// This is not a user-settable `THREAD_KICK` bit; `raven-abi::signal::KICK_KNOWN` keeps the
/// public word bounded. It closes the pre-delivery window in `ppoll`/`pselect`: the handler has
/// already run, but the wait that the caller was setting up must still see `EINTR`.
pub const KICK_SIGNAL: u32 = 1 << 31;

/// True when the calling thread has a sticky kick pending.
///
/// A kick without a `SIG_SETUP` registration is consumed here and is not an interrupt: it must
/// not turn a child-exit wait (or any other unrelated wait) into `EINTR`. With a registration the
/// bits stay in the word so the return-to-user path can deliver them to the user entry point.
pub fn take_kick() -> bool {
    current_thread().is_some_and(|thread| kick_pending(&thread))
}

/// Test (and, without a signal reason, consume) one thread's kick word.
///
/// Only a queued catchable signal makes a kick an `EINTR`: the retired `SIG_SETUP` entry, or the
/// C19 kernel `sigaction` path, which marks the reason on the thread before waking it. A bare
/// kick without either stays a plain wake. NetBSD `sleepq_block` has the same shape:
/// `LW_CATCHINTR` plus a catchable pending signal (`sigispending`/`issignal`), never a bare wake.
fn kick_pending(thread: &Thread) -> bool {
    let bits = thread.kick_bits.load(Ordering::Acquire);
    if bits & KICK_SIGNAL != 0 {
        // A caught signal was delivered between the mask install and this wait. Consume the
        // owed interruption together with the signal reason; the pending record still drives
        // the return-to-user handler entry.
        thread
            .kick_bits
            .fetch_and(!(KICK_SIGNAL | KICK_CHECK), Ordering::AcqRel);
        thread.signal_wake.store(false, Ordering::Release);
        return true;
    }
    if bits == 0 {
        return false;
    }
    if thread.signal_entry.load(Ordering::Acquire) != 0 {
        return true;
    }
    if thread.signal_wake.swap(false, Ordering::AcqRel) {
        // A mask change alone sets the reason: only a signal actually queued for this thread is
        // an interruption (FreeBSD `sigispending` before `sleepq_block` returns `EINTR`).
        let blocked = thread.sig_blocked.load(Ordering::Acquire);
        if thread.process.has_signal_for(Some(thread), !blocked) {
            return true;
        }
        thread.kick_bits.fetch_and(!KICK_CHECK, Ordering::AcqRel);
        return false;
    }
    thread.kick_bits.swap(0, Ordering::AcqRel);
    false
}

/// Register a timeout for the current blocking operation with its wake status.
#[allow(dead_code)] // Blocking primitives are consumed by the syscall/futex path (x86-64 today, S14c on aarch64).
pub fn add_sleep(token: u64, deadline: u64, status: isize) {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    let _guard = sync::critical();
    let mut slot = lock_cpu(this_cpu());
    let Some(state) = slot.as_mut() else {
        return;
    };
    let Some(current) = state.current.clone() else {
        return;
    };
    if current.block_token.load(Ordering::SeqCst) != token {
        return;
    }
    state
        .sleepers
        .insert(deadline, (Arc::clone(&current), token, status));
}

/// Finish a blocking operation: drop the token and any timeout that did not fire.
#[allow(dead_code)] // Blocking primitives are consumed by the syscall/futex path (x86-64 today, S14c on aarch64).
pub fn end_block(token: u64) {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    let _guard = sync::critical();
    let mut slot = lock_cpu(this_cpu());
    let Some(state) = slot.as_mut() else {
        return;
    };
    if let Some(current) = state.current.clone()
        && current.block_token.load(Ordering::SeqCst) == token
    {
        current.block_token.store(0, Ordering::SeqCst);
        current.pending_wake.store(false, Ordering::SeqCst);
        current.interruptible.store(false, Ordering::SeqCst);
    }
    let _ = state
        .sleepers
        .remove_where(|(_, entry_token, _)| *entry_token == token);
}

/// Record why a wakeup could not enqueue its thread (K391 diagnostic).
fn note_wake_fail(thread: &Thread, reason: u64, cpu: usize) {
    let detail =
        (reason << 56) | ((cpu as u64 & 0x00ff_ffff) << 32) | (thread.state() as u64 & 0xff);
    thread
        .process
        .wake_fail_detail
        .store(detail, Ordering::Relaxed);
    thread.process.wake_fail.fetch_add(1, Ordering::Relaxed);
}

/// Wake `thread`; `token` restricts the wakeup to the thread's current blocking operation.
pub fn wake(thread: Arc<Thread>, token: Option<u64>, status: isize) -> bool {
    if !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    let _guard = sync::critical();
    // Close the waiter/waker race: the target may be between its final `pending_wake` check
    // and `schedule_locked`. Holding the thread's block lock makes "read state" and "publish
    // the wake" atomic with the waiter's "set Blocked, re-check pending" sequence.
    let _block = lock_block(&thread);
    // A kick with no signal reason cannot run user code, so it is a plain wake, not an EINTR.
    // Keep the interrupt for a thread with a legacy SIG_SETUP entry or a queued kernel-path
    // signal; otherwise every successful timer or event wake would turn into EINTR.
    let status = if status == Errno::EINTR.to_ret()
        && thread.signal_entry.load(Ordering::Acquire) == 0
        && !thread.signal_wake.load(Ordering::Acquire)
    {
        0
    } else {
        status
    };
    if let Some(token) = token
        && thread.block_token.load(Ordering::SeqCst) != token
    {
        return false;
    }
    match thread.state() {
        ThreadState::Running => {
            // The waiter has not reached `block_current` yet; the flag makes it return without
            // sleeping. The first wakeup wins the status.
            if !thread.pending_wake.swap(true, Ordering::SeqCst) {
                thread.wake_status.store(status as i64, Ordering::SeqCst);
            }
            thread.process.wake_pending.fetch_add(1, Ordering::Relaxed);
            true
        }
        ThreadState::Blocked => {
            let cpu = target_cpu(&thread);
            let mut slot = lock_cpu(cpu);
            let Some(state) = slot.as_mut() else {
                note_wake_fail(&thread, 1, cpu);
                return false;
            };
            // Re-check under the owning CPU's lock; the thread may have been woken meanwhile.
            if thread.state() != ThreadState::Blocked
                || token.is_some_and(|token| thread.block_token.load(Ordering::SeqCst) != token)
            {
                note_wake_fail(&thread, 2, cpu);
                return false;
            }
            // K527: enqueue first and only then publish `Ready`. When the queue refuses (it
            // cannot under the MAX_THREADS bound), leave the thread Blocked with the wake
            // recorded and let the caller retry; queue pressure is never a thread exit.
            thread.wake_status.store(status as i64, Ordering::SeqCst);
            if state
                .runqueue
                .push_back(thread.effective_priority(), Arc::clone(&thread))
                .is_err()
            {
                note_wake_fail(&thread, 3, cpu);
                thread.pending_wake.store(true, Ordering::SeqCst);
                return false;
            }
            thread.set_state(ThreadState::Ready);
            state.publish_runnable(cpu);
            crate::syscall::dtrace::context::ready(&thread, status);
            thread.pending_wake.store(false, Ordering::SeqCst);
            thread
                .last_cpu
                .store(u32::try_from(cpu).unwrap_or(u32::MAX), Ordering::Release);
            thread
                .process
                .wake_last_cpu
                .store(u32::try_from(cpu).unwrap_or(u32::MAX), Ordering::Relaxed);
            state.need_resched = true;
            drop(slot);
            if cpu != this_cpu() {
                if thread.user && user_wake_trace() {
                    kprintln!("smp-user: wake tid {} -> cpu {}", thread.tid, cpu);
                }
                smp::bringup::send_reschedule(cpu);
            }
            true
        }
        ThreadState::Ready | ThreadState::Dead => false,
    }
}

/// Snapshot `(need_resched, runqueue_len)` for `cpu` (K391 diagnostic).
pub fn cpu_status(cpu: usize) -> (bool, usize) {
    let slot = lock_cpu(cpu);
    slot.as_ref().map_or((false, 0), |state| {
        (state.need_resched, state.runqueue.len())
    })
}

/// Total queued timeout sleepers across the online CPUs (S36 diagnostic).
pub fn sleepers_len() -> usize {
    let mut total = 0usize;
    for cpu in 0..smp::online_cpus() {
        let slot = lock_cpu(cpu);
        if let Some(state) = slot.as_ref() {
            total = total.saturating_add(state.sleepers.len());
        }
    }
    total
}

/// Total runnable threads across the online CPUs (S36 diagnostic).
pub fn runqueue_len() -> usize {
    let mut total = 0usize;
    for cpu in 0..smp::online_cpus() {
        let slot = lock_cpu(cpu);
        if let Some(state) = slot.as_ref() {
            total = total.saturating_add(state.runqueue.len());
        }
    }
    total
}

/// Current threads whose process is terminal (S36 diagnostic).
pub fn exiting_current() -> usize {
    let mut total = 0usize;
    for cpu in 0..smp::online_cpus() {
        let slot = lock_cpu(cpu);
        if let Some(state) = slot.as_ref()
            && state
                .current
                .as_ref()
                .is_some_and(|thread| thread.process.exiting.load(Ordering::Acquire))
        {
            total = total.saturating_add(1);
        }
    }
    total
}

/// CPU a blocked thread should resume on.
fn target_cpu(thread: &Thread) -> usize {
    let cpu = usize::try_from(thread.last_cpu.load(Ordering::Acquire)).unwrap_or(0);
    let online = smp::online_cpus();
    // A user thread resumes on the CPU it last ran on when user SMP is enabled; otherwise it
    // stays on the boot processor.
    let user_smp = thread.user && user_smp_enabled();
    if cpu < online && (!thread.user || user_smp) {
        cpu
    } else {
        0
    }
}

/// Pop one kernel thread from another CPU's queue. Only one remote slot is locked at a time.
fn try_steal(cpu: usize) -> bool {
    let online = smp::online_cpus();
    if online <= 1 {
        return false;
    }
    let mut offset = 1usize;
    while offset < online {
        let victim = cpu.saturating_add(offset).checked_rem(online).unwrap_or(0);
        let stolen = {
            let mut slot = lock_cpu(victim);
            match slot.as_mut() {
                Some(state) => match state.runqueue.pop_front() {
                    Some(thread) if !thread.user && !thread.pinned.load(Ordering::Relaxed) => {
                        state.publish_runnable(victim);
                        Some(thread)
                    }
                    Some(thread) => {
                        let _ = state
                            .runqueue
                            .push_back(thread.effective_priority(), Arc::clone(&thread));
                        None
                    }
                    None => None,
                },
                None => None,
            }
        };
        if let Some(thread) = stolen {
            // K527: queue membership is the only thing that makes the thread Ready. The victim
            // pop left it Ready but unqueued; only a successful destination push completes the
            // handoff.
            let pushed = {
                let mut slot = lock_cpu(cpu);
                match slot.as_mut() {
                    Some(state) => {
                        if state
                            .runqueue
                            .push_back(thread.effective_priority(), Arc::clone(&thread))
                            .is_ok()
                        {
                            state.publish_runnable(cpu);
                            state.need_resched = true;
                            true
                        } else {
                            false
                        }
                    }
                    None => false,
                }
            };
            if !pushed {
                // Destination full (impossible under the MAX_THREADS bound): restore the
                // thread to its victim queue; never mark a stolen thread Dead for pressure.
                let mut slot = lock_cpu(victim);
                if let Some(state) = slot.as_mut() {
                    let _ = state
                        .runqueue
                        .push_back(thread.effective_priority(), Arc::clone(&thread));
                    state.publish_runnable(victim);
                }
                return false;
            }
            thread
                .last_cpu
                .store(u32::try_from(cpu).unwrap_or(u32::MAX), Ordering::Release);
            return true;
        }
        offset = offset.saturating_add(1);
    }
    false
}

/// Terminate the calling thread. The last thread of a process terminates the process.
pub fn exit_thread(code: i32) -> ! {
    let thread = match current_thread() {
        Some(thread) => thread,
        None => crate::arch::halt(),
    };
    thread.exit_code.store(code, Ordering::SeqCst);
    // FreeBSD `thread_unlink`/NetBSD `lwp_free` remove the thread from the process linkage at
    // exit. The live list is weak, but an unremoved entry is a permanent 16-byte leak.
    thread.process.unregister_thread(&thread);
    crate::syscall::futex::remove_thread(thread.id);
    crate::sched::wait::WaitQueue::purge_thread(thread.id);
    thread.process.unregister_thread(&thread);
    // FreeBSD `thread_fini`/NetBSD `lwp_dtor`: a thread's turnstile registration does not outlive
    // the thread. The graph node holds base/effective map entries and donation edges; dropping it
    // here also restores any server or lock owner this thread was boosting.
    crate::sync::unregister_thread(thread.tid);
    // `block_current`/`sleep_until` exit a terminal-process thread before the caller runs
    // `end_block`, so the timeout entry (which holds an `Arc<Thread>`) must be removed here.
    cancel_thread_sleepers(thread.id);
    // The global kernel process also owns the uncounted idle contexts. FreeBSD's proc0
    // retains those threads when kthread_exit drops a temporary worker. Raven must not run
    // userspace process teardown just because its last *counted* kernel worker returned.
    if thread.process.thread_exited() && thread.process.id != 0 {
        s920_trace_report(thread.process.id);
        crate::process::notify_exit(code);
    }
    // The frame that switches away is abandoned on the dead stack, so its `Arc` local can never
    // be dropped. Hand the owning reference to the incoming context; publishing it to `REAP`
    // before the switch would let another CPU free this stack while it is still executing.
    let raw = Arc::into_raw(thread);
    let _guard = sync::critical();
    // This thread has been running since the previous switch on this CPU, so the previous
    // handoff and every filtered thread of that switch are off-CPU. Publish and reap them here
    // too: a chain of newly entered threads never resumes `schedule_locked`, and the dead stacks
    // must not accumulate until some later switch.
    publish_reap_handoff();
    reap_dead();
    let cpu = this_cpu();
    // SAFETY: the raw reference is owned by the handoff until the incoming context publishes it;
    // this thread keeps its own stack alive until the switch below.
    let dead = unsafe { &*raw };
    let to = {
        let mut slot = lock_cpu(cpu);
        let Some(state) = slot.as_mut() else {
            crate::arch::halt();
        };
        dead.set_state(ThreadState::Dead);
        let next = match state.runqueue.pop_front() {
            Some(next) => next,
            None => Arc::clone(&state.idle),
        };
        // The dying thread must not switch into a runnable sibling of its own terminal process:
        // the address space is gone and the sibling would resume user code on freed page tables.
        let next = retire_terminal(next, state, cpu);
        next.set_state(ThreadState::Running);
        next.slice_ticks.store(SLICE_TICKS, Ordering::Relaxed);
        next.last_cpu
            .store(u32::try_from(cpu).unwrap_or(u32::MAX), Ordering::Release);
        state.switches = state.switches.saturating_add(1);
        let to = Arc::as_ptr(&next);
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.begin_handoff(
            cpu,
            next.cr3(),
            next.root_incarnation(),
        );
        next.release_root_lease();
        state.current = Some(next);
        state.publish_runnable(cpu);
        terminal_switch_out(dead, cpu);
        // A thread that ran on this CPU after the previous handoff has already switched away,
        // so a still-pending handoff is safe to publish. Then park this dying thread's reference
        // for the incoming context.
        if let Some(previous) = state.reap_handoff.take() {
            push_reap(previous);
        }
        state.reap_handoff = Some(raw as usize);
        to
    };
    crate::memory::root_lifecycle::switch_pause(
        crate::memory::root_lifecycle::SwitchStage::AfterTerminalHandoff,
        cpu,
    );
    if crate::process::s194_trace() && dead.process.threads.load(Ordering::Acquire) == 0 {
        kprintln!(
            "s194: last-exit pid={} code={}",
            dead.process.id,
            dead.exit_code.load(Ordering::Acquire)
        );
    }
    // SAFETY: the critical section stays live on the dead thread's stack forever; the stack is
    // freed later by `reap_dead` from another thread's context. `to` is kept alive by
    // `state.current`; the dead stack owns no Arc to it.
    unsafe {
        context::switch(&*raw, &*to);
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Return-from-IRQ hook: switch to a ready thread when a reschedule is pending.
///
/// The aarch64 IRQ dispatcher calls this after the timer tick and before the vector restores the
/// interrupted frame. Like x86-64's `timer_return`, only a return to user mode preempts: kernel
/// threads reach a scheduling point through yield/block/sleep. `from_user` is false for the
/// current-EL IRQ slots (all of them until S14c).
#[cfg_attr(target_arch = "x86_64", allow(dead_code))] // x86-64 uses `timer_return` from its ISR stubs.
pub fn irq_return(from_user: bool) {
    if !from_user || !INITIALIZED.load(Ordering::Acquire) || !sync::preemption_enabled() {
        return;
    }
    // Kernel threads are cooperative: an IRQ that interrupts one must not switch away from it.
    // The `from_user` flag comes from the vector slot; this guard keeps a misclassified
    // current-EL slot from preempting a kernel worker.
    if !current_thread().is_some_and(|thread| thread.user) {
        return;
    }
    preempt_if_needed();
}

/// Deferred kernel-stack reaping.
///
/// A thread cannot free the stack it is running on, and the `Arc<Thread>` local in the frame
/// that switches away is abandoned with that stack.  `exit_thread` (and the terminal-process
/// filter) therefore hand the owning reference to this queue; the next scheduling point on
/// another thread turns it back into an `Arc`, frees the stack and drops the reference.
///
/// Freeing from `sched/mod.rs` keeps the stack allocator in `thread.rs` untouched: the block is
/// deallocated with the exact layout `allocate_kernel_stack` used.  The only obstacle is its
/// guard page, which `allocate_kernel_stack` unmaps and whose physical frame the unmap discards;
/// a reused block would fail that unmap.  The reaper therefore remaps the guard page to one
/// shared zeroed frame before freeing, so the next allocation over the block can unmap it
/// again.  The shared frame is never read and costs one frame in total.
static REAP: SpinMutex<Vec<usize>> = SpinMutex::new(Vec::new());

fn push_reap(raw: usize) {
    REAP.lock().push(raw);
}

/// Publish the dying thread's stack handoff after this CPU has switched onto the incoming thread.
///
/// The outgoing thread may still be executing on its own stack until `context::switch` completes;
/// only the resumed thread may queue that stack for the reaper.
fn publish_reap_handoff() {
    let mut slot = lock_cpu(this_cpu());
    if let Some(state) = slot.as_mut()
        && (state.reap_handoff.is_some() || !state.retire_pending.is_empty())
    {
        // Same slot -> REAP order as exit_thread. A ThreadSlot stays live
        // until its final Arc drops, bounding the union by MAX_THREADS.
        let mut reap = REAP.lock();
        if let Some(raw) = state.reap_handoff.take() {
            reap.push(raw);
        }
        reap.append(&mut state.retire_pending);
    }
}

/// Number of dead threads waiting for the next scheduling point (S36b diagnostic).
pub fn reap_pending() -> usize {
    REAP.lock().len()
}

/// Scheduler holders of `thread_id`: `[current, runqueue, sleepers, reap]` (S36 diagnostic).
///
/// Each count is per-CPU; a thread can appear in more than one category (for example a woken
/// thread whose sleep entry has not expired yet). The caller must not hold a CPU slot lock.
pub fn holder_state(thread_id: u64) -> [u64; 4] {
    let mut stats = [0u64; 4];
    if !INITIALIZED.load(Ordering::Acquire) {
        return stats;
    }
    // The per-CPU slot locks are normally taken with interrupts masked (the timer tick uses the
    // same lock). The census must do the same, or the timer ISR on this CPU spins on the lock the
    // census holds.
    let _guard = sync::critical();
    for cpu in 0..smp::online_cpus() {
        let Some(slot) = try_lock_cpu(cpu) else {
            continue;
        };
        let Some(state) = slot.as_ref() else {
            continue;
        };
        if state
            .current
            .as_ref()
            .is_some_and(|thread| thread.id == thread_id)
        {
            stats[0] = stats[0].saturating_add(1);
        }
        if state.runqueue.iter().any(|thread| thread.id == thread_id) {
            stats[1] = stats[1].saturating_add(1);
        }
        if state
            .sleepers
            .iter()
            .any(|(thread, _, _)| thread.id == thread_id)
        {
            stats[2] = stats[2].saturating_add(1);
        }
    }
    let Some(reap) = REAP.try_lock() else {
        return stats;
    };
    for raw in reap.iter() {
        // SAFETY: every entry is an `Arc::into_raw` owned by REAP; the lock keeps it live and the
        // reaper only removes entries under the same lock.
        let thread = unsafe { &*(*raw as *const Thread) };
        if thread.id == thread_id {
            stats[3] = stats[3].saturating_add(1);
        }
    }
    stats
}

/// Threads waiting for the deferred stack reaper (S36 timeout diagnostic).
pub fn reap_len() -> usize {
    REAP.lock().len()
}

/// Queue a thread whose stack must be freed by the next scheduling point.
///
/// Used for creation rollback (a thread that was never enqueued) as well as for dead threads.
pub fn reap_thread(thread: Arc<Thread>) {
    push_reap(Arc::into_raw(thread) as usize);
}

/// Drop the owning references of every queued dead thread.  Runs from process context on a live
/// stack after a context switch.
///
/// The 16 KiB kernel stack itself is not freed yet: the allocation and its unmapped guard page
/// live in `kernel/src/sched/thread.rs` (not in this ticket's Owns), and freeing the heap block
/// here would break the next `allocate_kernel_stack` that reuses it (its guard unmap must find
/// the page present - see S36's report).  The Thread and Process Arcs are released here.
fn reap_dead() {
    let pending = REAP.lock().len();
    for _ in 0..pending {
        let Some(raw) = REAP.lock().pop() else { break };
        // SAFETY: each pointer was produced by `Arc::into_raw` exactly once and is owned by the
        // queue; the thread is neither current nor runnable.
        let thread = unsafe { Arc::from_raw(raw as *const Thread) };
        // A terminal-process filter reaps a runnable thread without resuming the frame that
        // switched it out; the self-reference parked by `schedule_locked` is released here with
        // the reaper's own reference. Without this, the abandoned stack owns an Arc forever.
        let parked = thread.parked.swap(0, Ordering::AcqRel);
        if parked != 0 {
            // SAFETY: `schedule_locked` parked exactly one owning reference before switching out,
            // and this thread never resumed to reclaim it.
            drop(unsafe { Arc::from_raw(parked as *const Thread) });
        }
        self::thread::free_kernel_stack(thread.kernel_stack_base, thread.kernel_stack_top);
        drop(thread);
    }
}

/// Number of successful context switches across all CPUs.
pub fn switch_count() -> u64 {
    if !INITIALIZED.load(Ordering::Acquire) {
        return 0;
    }
    // Same local discipline as every other scheduler mutation: the timer tick takes
    // `sync::critical` and then the per-CPU slot lock, so the monitor must too.  Without it an
    // interrupt on this CPU could re-enter `tick` and deadlock on the slot lock held here.
    let _guard = sync::critical();
    let mut total = 0u64;
    for cpu in 0..smp::online_cpus() {
        let slot = lock_cpu(cpu);
        if let Some(state) = slot.as_ref() {
            total = total.saturating_add(state.switches);
        }
    }
    total
}

const _: () = assert!(SLICE_TICKS == 10);
