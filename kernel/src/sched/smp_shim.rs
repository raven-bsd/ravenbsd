// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! aarch64 SMP: per-CPU state, PSCI bring-up, cross-CPU reschedule IPIs and TLB shootdown.
//!
//! This replaces the single-CPU `smp_shim` stand-in. Kernel and user threads may run on
//! application processors; the scheduler spreads user threads by default (`smp_user=off` is the
//! emergency disable), and every user mapping change is broadcast to the other CPUs through the
//! SGI mailbox below.

use core::sync::atomic::{AtomicUsize, Ordering};

/// Maximum CPUs in the per-CPU tables.
pub const MAX_CPUS: usize = 64;

/// SGI used to request a reschedule.
pub const SGI_RESCHEDULE: u32 = 0;
/// SGI used for a TLB shootdown.
pub const SGI_TLB: u32 = 1;

static ONLINE: AtomicUsize = AtomicUsize::new(1);

/// Number of CPUs currently online, including the boot processor.
pub fn online_cpus() -> usize {
    ONLINE.load(Ordering::Acquire).clamp(1, MAX_CPUS)
}

/// Publish the number of CPUs that completed bring-up.
pub(crate) fn set_online(count: usize) {
    ONLINE.store(count.clamp(1, MAX_CPUS), Ordering::Release);
}

/// Bring up the application processors and install the SGI gates.
pub fn platform_init() {
    bringup::platform_init();
}

/// Per-CPU accessors shared by the scheduler, `sync` and the architecture code.
pub mod percpu {
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::MAX_CPUS;

    static PREEMPT: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
    /// One while this CPU holds an address-space mutex that may need a TLB shootdown.
    static UNMAP_LOCK_HELD: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

    /// Index of the CPU executing this code.
    #[inline]
    pub fn this_cpu() -> usize {
        crate::arch::percpu::this_cpu()
    }

    /// Current preemption nesting depth of this CPU.
    #[inline]
    pub fn preempt_count() -> u32 {
        PREEMPT
            .get(this_cpu())
            .map(|counter| counter.load(Ordering::SeqCst))
            .unwrap_or(0)
    }

    /// Install a thread's saved preemption depth on this CPU.
    #[inline]
    pub fn set_preempt_count(value: u32) {
        if let Some(counter) = PREEMPT.get(this_cpu()) {
            counter.store(value, Ordering::SeqCst);
        }
    }

    /// Enter one nesting level.
    #[inline]
    pub fn preempt_inc() {
        if let Some(counter) = PREEMPT.get(this_cpu()) {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Leave one nesting level.
    #[inline]
    pub fn preempt_dec() {
        if let Some(counter) = PREEMPT.get(this_cpu()) {
            counter.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Record the current thread pointer on this CPU.
    #[inline]
    pub fn set_current_thread(value: u64) {
        crate::arch::percpu::set_current_thread(value);
    }

    /// Record the kernel stack top on this CPU.
    #[inline]
    pub fn set_kernel_rsp(value: u64) {
        crate::arch::percpu::set_kernel_sp(value);
    }

    /// Mark one CPU online after its scheduler slot is installed.
    #[inline]
    pub fn mark_online(cpu: usize) {
        crate::arch::percpu::mark_online(cpu);
    }

    /// Record a page-fault diagnostic stage (x86-only in this tree).
    #[inline]
    pub fn note_page_fault_phase(_phase: u64) {}

    /// Read the page-fault diagnostic stage (x86-only in this tree).
    #[allow(dead_code)]
    #[inline]
    pub fn page_fault_phase(_cpu: usize) -> u64 {
        0
    }

    /// Mark whether this CPU holds an address-space mutex across a potential TLB shootdown.
    #[inline]
    pub fn note_unmap_lock_held(active: bool) {
        if let Some(slot) = UNMAP_LOCK_HELD.get(this_cpu()) {
            slot.store(active, Ordering::Relaxed);
        }
    }

    /// True when this CPU holds an address-space mutex across a potential TLB shootdown.
    #[inline]
    pub fn unmap_lock_held() -> bool {
        UNMAP_LOCK_HELD
            .get(this_cpu())
            .is_some_and(|slot| slot.load(Ordering::Relaxed))
    }

    /// Record a wait-queue diagnostic stage.
    #[inline]
    pub fn note_wait_phase(_phase: u64) {}

    /// Read the wait-queue diagnostic stage.
    #[allow(dead_code)]
    #[inline]
    pub fn wait_phase(_cpu: usize) -> u64 {
        0
    }
}

/// Application-processor bring-up and cross-CPU wakeups.
pub mod bringup {
    /// Start the secondary CPUs and publish how many completed bring-up.
    pub fn platform_init() {
        let cmdline = crate::cmdline::CmdLine::parse(crate::memory::paging::cmdline());
        super::shootdown::set_ack_injections(
            cmdline.flag("s210-tlb-late-ack"),
            cmdline.flag("s210a-tlb-ack-lost"),
        );
        let _ = crate::arch::aarch64::gic::init_cpu();
        let online = crate::arch::aarch64::ap_start::bring_up();
        super::set_online(online);
    }

    /// Ask `cpu` to reschedule.
    pub fn send_reschedule(cpu: usize) {
        let _ = crate::arch::aarch64::gic::send_sgi(cpu, super::SGI_RESCHEDULE);
    }
}

/// Cross-CPU TLB shootdown.
///
/// A CPU that changes a user mapping publishes the page-aligned range, sends [`super::SGI_TLB`]
/// to every other online CPU and waits for each acknowledgement before the caller may reuse the
/// old frames. The local flush is the fast path and runs without taking the mailbox lock. The
/// protocol mirrors the x86-64 `smp::shootdown` mailbox, adapted to aarch64's SGI and `tlbi`
/// instructions.
///
/// # Locking and interrupt contract
///
/// * The caller may hold any address-space lock, but must not hold the scheduler's per-CPU slot
///   lock: the SGI handler only touches this module's atomics and executes `tlbi`/`dsb`.
/// * [`ACTIVE`] serialises shootdowns system-wide, so the single shared range is unambiguous.
///   A second shooter waits with interrupts enabled (preemption stays disabled), so it can take
///   the active shooter's TLB SGI instead of timing out. The acknowledgement wait also enables
///   interrupts; the guard restores the caller's original DAIF on every path.
/// * The 100 ms deadline is diagnostic only. A late acknowledgement is still an acknowledgement:
///   the pending sequence stays published, so a target that takes the SGI after the shooter has
///   moved on still invalidates its own TLB.
/// * The wait itself is bounded by [`ACK_HOLD_NS`]. aarch64 delivers the shootdown through a
///   maskable IRQ and `DAIF` is masked for every exception entry, so a target inside a long
///   kernel path (a page fault or a syscall that waits on the address-space mutex the shooter
///   holds) cannot acknowledge at all. S210 waited without a bound and that turned the boot into
///   a hang after `getty up` on a four-CPU machine. When the bound expires the shooter reports
///   `false`; `UnmapDeferred::finish` then quarantines the frames with accounting and the syscall
///   reports `EAGAIN`, so no frame is reused under a possibly stale translation. The permissive
///   donors avoid an unbounded per-CPU TLB wait the same way:
///   NetBSD `pmap_tlb` resets the ASID and lets the target re-allocate instead of waiting, and
///   FreeBSD `pmap_tlb_shootdown_bystanders` sends the IPI and returns.
///
/// Memory ordering: the shooter stores the range and the per-CPU pending sequence with `SeqCst`
/// before sending the SGI; the handler loads them with `SeqCst`, invalidates the range, then
/// stores the acknowledgement with `SeqCst`. The shooter's `SeqCst` acknowledgement load
/// therefore observes the flush before the caller reuses the frames.
///
/// # Fault injection
///
/// The `s210-tlb-late-ack` boot flag arms a one-shot late acknowledgement: one target delays
/// inside the SGI handler for longer than the diagnostic bound. It exists so the regression test
/// can place a real acknowledgement after the deadline; it never fires unless the flag is present.
/// The `s210a-tlb-ack-lost` flag arms a one-shot lost acknowledgement: every delivery of one
/// sequence returns without acknowledging it, which models a target that cannot take the maskable
/// SGI at all. It exists so the boot-path regression can prove that an unacknowledged shootdown
/// releases the wait instead of stopping the boot.
pub mod shootdown {
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use crate::arch::aarch64::gic;
    use crate::kprintln;
    use crate::sched::smp::percpu;
    use crate::time;

    use super::MAX_CPUS;

    /// Diagnostic acknowledgement-delay bound, not a give-up bound.
    const ACK_DELAY_NS: u64 = 100_000_000;
    /// How long a shooter waits for a target acknowledgement before it releases the wait.
    ///
    /// The bound is one second: every resolved late acknowledgement in the recorded aarch64 boot
    /// runs settled well inside it, while the stalls that hang the boot never resolve at all.
    const ACK_HOLD_NS: u64 = 1_000_000_000;

    /// Save DAIF and mask all interrupts, mirroring `sync::disable_interrupts` without changing
    /// the shared lock module. The guard restores the exact caller state.
    fn save_and_disable_interrupts() -> u64 {
        let flags: u64;
        // SAFETY: DAIF is an EL1 system register; the paired restore writes the saved value.
        unsafe {
            core::arch::asm!(
                "mrs {flags}, daif",
                "msr daifset, #0xf",
                flags = out(reg) flags,
                options(nomem, nostack, preserves_flags),
            );
        }
        flags
    }

    fn restore_interrupts(flags: u64) {
        // SAFETY: the value was captured by `save_and_disable_interrupts` on this CPU.
        unsafe {
            core::arch::asm!(
                "msr daif, {flags}",
                flags = in(reg) flags,
                options(nomem, nostack, preserves_flags),
            );
        }
    }

    fn enable_local_interrupts() {
        // SAFETY: the vectors and GIC are installed before SMP shootdowns run.
        unsafe {
            core::arch::asm!("msr daifclr, #2", options(nomem, nostack, preserves_flags));
        }
    }

    fn disable_local_interrupts() {
        // SAFETY: the caller restores the saved DAIF when the active guard drops.
        unsafe {
            core::arch::asm!("msr daifset, #2", options(nomem, nostack, preserves_flags));
        }
    }

    static ACTIVE: AtomicBool = AtomicBool::new(false);

    /// Serialises the active request. A waiter spins with interrupts enabled so the current
    /// shooter's SGI can be taken; preemption stays disabled so the request cannot migrate.
    struct ActiveGuard {
        flags: u64,
    }

    impl ActiveGuard {
        fn acquire() -> Self {
            let flags = save_and_disable_interrupts();
            percpu::preempt_inc();
            loop {
                if !ACTIVE.swap(true, Ordering::AcqRel) {
                    break;
                }
                enable_local_interrupts();
                while ACTIVE.load(Ordering::Acquire) {
                    core::hint::spin_loop();
                }
                disable_local_interrupts();
            }
            Self { flags }
        }
    }

    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            ACTIVE.store(false, Ordering::Release);
            percpu::preempt_dec();
            restore_interrupts(self.flags);
        }
    }

    static ADDRESS: AtomicU64 = AtomicU64::new(0);
    static LENGTH: AtomicU64 = AtomicU64::new(0);
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    static PENDING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static ACKED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static LAST: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static FLUSHES: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static SHOOTDOWNS: AtomicU64 = AtomicU64::new(0);
    static IPIS: AtomicU64 = AtomicU64::new(0);
    static DELIVERY_FAILURES: AtomicU64 = AtomicU64::new(0);
    /// One-shot late-acknowledgement delay armed by `s210-tlb-late-ack`; 0 when disarmed.
    static INJECT_ACK_DELAY_NS: AtomicU64 = AtomicU64::new(0);
    /// One-shot lost-acknowledgement injection armed by `s210a-tlb-ack-lost`.
    static INJECT_LOST_ACK: AtomicBool = AtomicBool::new(false);
    /// Sequence whose acknowledgement is dropped; every delivery of it is dropped, so a
    /// duplicate SGI cannot rescue the shooter.
    static DROP_ACK_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    /// Delay one target's acknowledgement; consumed by the SGI handler.
    static NEXT_ACK_DELAY_NS: AtomicU64 = AtomicU64::new(0);
    /// Target delay used by `s210-tlb-late-ack`; past the 100 ms diagnostic, inside the hold bound.
    const LATE_ACK_DELAY_NS: u64 = 150_000_000;

    /// Arm the one-shot acknowledgement injections from the boot command line.
    pub fn set_ack_injections(late_ack: bool, lost_ack: bool) {
        INJECT_ACK_DELAY_NS.store(
            if late_ack { LATE_ACK_DELAY_NS } else { 0 },
            Ordering::Release,
        );
        INJECT_LOST_ACK.store(lost_ack, Ordering::Release);
    }

    /// Invalidate `start..start + len` on every online CPU.
    ///
    /// The local CPU is always flushed. Remote CPUs that can hold a translation of the range
    /// receive one SGI and acknowledge after executing the invalidation. The set is the CPUs
    /// whose published TTBR0 names the shooter's user root, i.e. the CPUs running the address
    /// space being changed: FreeBSD `pm_active` and NetBSD `pm_cpus` keep the same set. The
    /// broadcast `tlbi` already covers every CPU; the acknowledgement is the quiesce that says
    /// the target can no longer use an older translation. A CPU that later switches to the
    /// address space invalidates its own ASID in `mmu::switch_ttbr0`, so an inactive CPU cannot
    /// resurrect a stale entry. A target that misses the 100 ms diagnostic is reported with its
    /// sequence; a target that is still silent at the [`ACK_HOLD_NS`] bound is reported with a
    /// release line and makes the call return `false`, so the caller leaks the frames instead of
    /// recycling them.
    pub fn flush_range(start: u64, len: u64) -> bool {
        flush_range_for_root(0, start, len)
    }

    /// Invalidate `start..start + len` in the address space rooted at `root`.
    ///
    /// `root == 0` means the caller does not know the address space; the shooter's own user root
    /// is used when it has one, and every CPU is targeted for a kernel context.
    pub fn flush_range_for_root(root: u64, start: u64, len: u64) -> bool {
        debug_assert!(
            !crate::sched::smp::percpu::unmap_lock_held(),
            "TLB shootdown while holding the address-space lock"
        );
        if len == 0 {
            return true;
        }
        let me = crate::sched::smp::percpu::this_cpu();
        let online = super::online_cpus();
        let local_root = crate::arch::mmu::local_user_root();
        let known_root = root != 0;
        // A kernel context has no user root to compare; target every CPU so a kernel mapping
        // change is never assumed to be local.
        let by_root = known_root
            || (crate::sched::current_thread().is_some_and(|thread| thread.user)
                && local_root != 0);
        let target_root = if known_root { root } else { local_root };
        crate::arch::mmu::tlb_flush_range(start, len);
        if online <= 1 {
            return true;
        }

        let _guard = ActiveGuard::acquire();
        let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        ADDRESS.store(start, Ordering::SeqCst);
        LENGTH.store(len, Ordering::SeqCst);

        let mut targeted = [false; MAX_CPUS];
        let mut cpu = 0usize;
        while cpu < online {
            let target = crate::memory::protect_complete::targets_cpu(
                by_root,
                target_root,
                crate::arch::mmu::current_user_root(cpu),
                cpu == me,
            );
            if let Some(slot) = targeted.get_mut(cpu) {
                *slot = target;
            }
            if target {
                if let Some(acked) = ACKED.get(cpu) {
                    acked.store(0, Ordering::SeqCst);
                }
                if let Some(pending) = PENDING.get(cpu) {
                    pending.store(sequence, Ordering::SeqCst);
                }
            }
            cpu = cpu.saturating_add(1);
        }

        let mut delivered = [false; MAX_CPUS];
        let mut sent = 0u64;
        cpu = 0;
        while cpu < online {
            if targeted.get(cpu).copied().unwrap_or(false) {
                if INJECT_LOST_ACK.swap(false, Ordering::AcqRel) {
                    DROP_ACK_SEQUENCE.store(sequence, Ordering::SeqCst);
                }
                let inject = INJECT_ACK_DELAY_NS.swap(0, Ordering::AcqRel);
                if inject != 0 {
                    NEXT_ACK_DELAY_NS.store(inject, Ordering::Release);
                }
                let ok = gic::send_sgi(cpu, super::SGI_TLB).is_ok();
                if let Some(slot) = delivered.get_mut(cpu) {
                    *slot = ok;
                }
                if ok {
                    sent = sent.saturating_add(1);
                }
            }
            cpu = cpu.saturating_add(1);
        }
        IPIS.fetch_add(sent, Ordering::SeqCst);
        SHOOTDOWNS.fetch_add(1, Ordering::SeqCst);

        // A target that is inside this module waiting for the active slot must be able to take
        // the SGI. The guard restores the caller's original DAIF when this function returns.
        enable_local_interrupts();
        let shot = time::now_ns();
        let wait = crate::memory::protect_complete::TlbWait::new(shot, ACK_DELAY_NS, ACK_HOLD_NS);
        let mut all_acked = true;
        let mut warned = false;
        cpu = 0;
        while cpu < online {
            if targeted.get(cpu).copied().unwrap_or(false) {
                if !delivered.get(cpu).copied().unwrap_or(false) {
                    // A target that could not be signalled never acknowledges. Clear its
                    // mailbox and report the failed delivery without waiting for an ack.
                    if let Some(pending) = PENDING.get(cpu) {
                        pending.store(0, Ordering::SeqCst);
                    }
                    DELIVERY_FAILURES.fetch_add(1, Ordering::SeqCst);
                    all_acked = false;
                    cpu = cpu.saturating_add(1);
                    continue;
                }
                let Some(acked) = ACKED.get(cpu) else {
                    cpu = cpu.saturating_add(1);
                    continue;
                };
                while acked.load(Ordering::SeqCst) != sequence {
                    let now = time::now_ns();
                    if wait.past_diagnostic(now) && !warned {
                        // The target is late. Keep the request published so a target that takes
                        // the SGI later still invalidates its own TLB, and report the sequence.
                        warned = true;
                        kprintln!(
                            "aarch64-smp: tlb shootdown ack delay on cpu {cpu} seq={sequence}"
                        );
                    }
                    if wait.released(now) {
                        // The target never acknowledged inside the hold bound. A maskable SGI
                        // cannot reach a CPU that has been in a masked kernel path since the
                        // send; stop waiting and let the caller quarantine the frames instead
                        // of reusing them under a possibly stale translation.
                        kprintln!(
                            "aarch64-smp: tlb shootdown ack release on cpu {cpu} seq={sequence}"
                        );
                        all_acked = false;
                        break;
                    }
                    core::hint::spin_loop();
                }
            }
            cpu = cpu.saturating_add(1);
        }
        disable_local_interrupts();
        all_acked
    }

    /// Handle the TLB SGI on this CPU: invalidate the published range and acknowledge it.
    pub fn handle_ipi() {
        let cpu = crate::sched::smp::percpu::this_cpu();
        let drop = DROP_ACK_SEQUENCE.load(Ordering::SeqCst);
        if drop != 0 && PENDING.get(cpu).map(|slot| slot.load(Ordering::SeqCst)) == Some(drop) {
            // Fault injection: model a target that cannot take the maskable SGI. The sequence
            // stays published and no acknowledgement is written for any delivery of it.
            return;
        }
        let delay = NEXT_ACK_DELAY_NS.swap(0, Ordering::AcqRel);
        if delay != 0 {
            time::delay_ns(delay);
        }
        let Some(pending) = PENDING.get(cpu) else {
            return;
        };
        let sequence = pending.load(Ordering::SeqCst);
        let last = LAST.get(cpu);
        if sequence == 0 || last.is_some_and(|value| value.load(Ordering::SeqCst) == sequence) {
            return;
        }
        let start = ADDRESS.load(Ordering::SeqCst);
        let len = LENGTH.load(Ordering::SeqCst);
        crate::arch::mmu::tlb_flush_range(start, len);
        if let Some(counter) = FLUSHES.get(cpu) {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(slot) = last {
            slot.store(sequence, Ordering::SeqCst);
        }
        if let Some(acked) = ACKED.get(cpu) {
            acked.store(sequence, Ordering::SeqCst);
        }
    }

    /// Number of TLB SGIs handled by `cpu` (diagnostics and the SMP selftest).
    pub fn flush_count(cpu: usize) -> u64 {
        FLUSHES
            .get(cpu)
            .map(|counter| counter.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Number of shootdowns started by any CPU.
    pub fn shootdown_count() -> u64 {
        SHOOTDOWNS.load(Ordering::Relaxed)
    }

    /// Number of TLB SGIs sent to remote CPUs.
    pub fn ipi_count() -> u64 {
        IPIS.load(Ordering::Relaxed)
    }

    /// Number of remote CPUs that could not be signalled. A late acknowledgement is not a
    /// failure; only a failed SGI delivery is counted here.
    pub fn timeout_count() -> u64 {
        DELIVERY_FAILURES.load(Ordering::Relaxed)
    }
}

/// The kernel-thread SMP proof used by `selftest=smp`.
///
/// Four pinned kernel workers count increments on the online CPUs and yield on every iteration,
/// so an application processor can only finish its worker if it keeps resuming after timer
/// interrupts. Each worker records the CPU it ran on without touching the console; the boot
/// processor's monitor reads those counters and proves that every AP ran one before exiting
/// QEMU with success.
///
/// A second pair of kernel threads is pinned to the first AP and alternates between two known
/// `Q31` values across `yield_now()`. Both run on the same CPU, so each switch must park the
/// outgoing thread's FP/SIMD area and restore the incoming one; without that the resumed thread
/// would observe its peer's pattern.
pub mod selftest {
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    use crate::kprintln;
    use crate::sched;

    use super::{MAX_CPUS, percpu};

    const WORKERS: usize = 4;
    const ITERATIONS: u32 = 2_000;
    /// Rounds each FP/SIMD ping-pong thread runs.
    const FPU_ROUNDS: u32 = 200;

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    static DONE: AtomicU32 = AtomicU32::new(0);
    static FPU_DONE: AtomicU32 = AtomicU32::new(0);
    static FPU_FAILURES: AtomicU32 = AtomicU32::new(0);
    /// Per-CPU worker entries. APs only bump their own slot; the BSP monitor prints it.
    static SEEN: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];

    /// Run the kernel-thread SMP proof; on success this exits QEMU.
    pub fn run() -> ! {
        let cpus = super::online_cpus();
        kprintln!("aarch64-smp: online cpus={cpus}");
        let workers: [(&str, fn()); WORKERS] = [
            ("aarch64-smp-worker-0", worker0),
            ("aarch64-smp-worker-1", worker1),
            ("aarch64-smp-worker-2", worker2),
            ("aarch64-smp-worker-3", worker3),
        ];
        for (index, (name, entry)) in workers.iter().enumerate() {
            let target = index.min(cpus.saturating_sub(1));
            if let Err(error) = sched::spawn_kernel_on(target, name, *entry) {
                kprintln!("aarch64-smp: spawn failed: {error:?}");
                crate::boot::exit_qemu(0x11);
            }
        }
        // Both FP/SIMD threads share the first application processor so their Q31 writes
        // interleave through real context switches.
        let fpu_cpu = 1.min(cpus.saturating_sub(1));
        for (name, entry) in [
            ("aarch64-smp-fpu-a", fpu_a as fn()),
            ("aarch64-smp-fpu-b", fpu_b as fn()),
        ] {
            if let Err(error) = sched::spawn_kernel_on(fpu_cpu, name, entry) {
                kprintln!("aarch64-smp: fpu spawn failed: {error:?}");
                crate::boot::exit_qemu(0x11);
            }
        }
        // Keep the monitor on the boot processor: the ASID rollover workers run with interrupts
        // masked on every application processor and must not starve the coordinator.
        if let Err(error) = sched::spawn_kernel_on(0, "aarch64-smp-monitor", monitor) {
            kprintln!("aarch64-smp: monitor spawn failed: {error:?}");
            crate::boot::exit_qemu(0x11);
        }
        sched::start()
    }

    fn worker0() {
        worker();
    }

    fn worker1() {
        worker();
    }

    fn worker2() {
        worker();
    }

    fn worker3() {
        worker();
    }

    fn worker() {
        let cpu = percpu::this_cpu();
        if let Some(seen) = SEEN.get(cpu) {
            seen.fetch_add(1, Ordering::SeqCst);
        }
        let mut iteration = 0u32;
        while iteration < ITERATIONS {
            COUNTER.fetch_add(1, Ordering::SeqCst);
            sched::yield_now();
            iteration = iteration.saturating_add(1);
        }
        DONE.fetch_add(1, Ordering::SeqCst);
        sched::exit_thread(0)
    }

    fn fpu_a() {
        fpu_ping_pong(0xa5a5_0000_0000_0000);
    }

    fn fpu_b() {
        fpu_ping_pong(0x5a5a_0000_0000_0000);
    }

    /// Write a private pattern into `Q31`, yield, and require it back after the switch.
    ///
    /// The kernel is soft-float, so only the scheduler's per-thread save/restore can explain a
    /// preserved value: the sibling thread on this CPU overwrites `Q31` on every round.
    fn fpu_ping_pong(tag: u64) {
        let mut round = 0u32;
        while round < FPU_ROUNDS {
            let expected = tag | u64::from(round);
            set_q31(expected);
            sched::yield_now();
            if read_q31() != expected {
                FPU_FAILURES.fetch_add(1, Ordering::SeqCst);
            }
            round = round.saturating_add(1);
        }
        FPU_DONE.fetch_add(1, Ordering::SeqCst);
        sched::exit_thread(0)
    }

    fn set_q31(value: u64) {
        // SAFETY: `Q31` is not an ABI register the soft-float compiler allocates, and the `.arch`
        // directive enables the FP/SIMD encodings this target does not assemble by default.
        unsafe {
            core::arch::asm!(
                ".arch armv8-a+fp+simd",
                "fmov d31, {value}",
                value = in(reg) value,
                options(nostack, preserves_flags),
            );
        }
    }

    fn read_q31() -> u64 {
        let value: u64;
        // SAFETY: as in `set_q31`; the read has no side effects.
        unsafe {
            core::arch::asm!(
                ".arch armv8-a+fp+simd",
                "fmov {value}, d31",
                value = out(reg) value,
                options(nostack, preserves_flags),
            );
        }
        value
    }

    /// Prove the remote TLB shootdown: every online AP must acknowledge every published range.
    ///
    /// Each round publishes a fresh sequence and waits for all acknowledgements; the summary line
    /// quotes the real counters (rounds, SGIs sent, SGIs handled, timeouts) so the report never
    /// relies on an assumed delivery.
    fn tlb_shootdown_proof(online: usize) {
        const ROUNDS: u64 = 8;
        if online <= 1 {
            kprintln!("aarch64-smp: tlb skipped cpus=1");
            return;
        }
        let mut before = [0u64; MAX_CPUS];
        let mut cpu = 0usize;
        while cpu < online {
            if let Some(slot) = before.get_mut(cpu) {
                *slot = super::shootdown::flush_count(cpu);
            }
            cpu = cpu.saturating_add(1);
        }
        let mut rounds_ok = 0u64;
        let mut round = 0u64;
        while round < ROUNDS {
            // The address does not have to be mapped: it only feeds `tlbi vaae1is`.
            let start = 0x1000u64.saturating_add(round.saturating_mul(0x1000));
            if super::shootdown::flush_range(start, 0x1000) {
                rounds_ok = rounds_ok.saturating_add(1);
            }
            round = round.saturating_add(1);
        }
        let mut acked = 0u64;
        cpu = 0usize;
        while cpu < online {
            let previous = before.get(cpu).copied().unwrap_or(0);
            let handled = super::shootdown::flush_count(cpu).saturating_sub(previous);
            acked = acked.saturating_add(handled);
            kprintln!("aarch64-smp: tlb cpu={cpu} handled={handled}");
            cpu = cpu.saturating_add(1);
        }
        let expected_acks =
            ROUNDS.saturating_mul(u64::try_from(online.saturating_sub(1)).unwrap_or(0));
        kprintln!(
            "aarch64-smp: tlb shootdowns={} ipis={} acked={} timeouts={}",
            super::shootdown::shootdown_count(),
            super::shootdown::ipi_count(),
            acked,
            super::shootdown::timeout_count()
        );
        if rounds_ok != ROUNDS || acked != expected_acks || super::shootdown::timeout_count() != 0 {
            kprintln!(
                "aarch64-smp: tlb failed rounds={rounds_ok} expected={ROUNDS} acks={acked} expected_acks={expected_acks}"
            );
            crate::boot::exit_qemu(0x11);
        }
    }

    fn monitor() {
        let start = crate::time::now_ns();
        while DONE.load(Ordering::SeqCst) < WORKERS as u32 {
            if crate::time::now_ns().saturating_sub(start) > 10_000_000_000 {
                kprintln!("aarch64-smp: timeout done={}", DONE.load(Ordering::SeqCst));
                crate::boot::exit_qemu(0x11);
            }
            crate::sched::sleep::sleep_ns(1_000_000);
        }
        let expected = u64::try_from(WORKERS)
            .unwrap_or(0)
            .saturating_mul(u64::from(ITERATIONS));
        let total = COUNTER.load(Ordering::SeqCst);
        if total != expected {
            kprintln!("aarch64-smp: counter={total} expected={expected}");
            crate::boot::exit_qemu(0x11);
        }
        let deadline = crate::time::now_ns().saturating_add(10_000_000_000);
        while FPU_DONE.load(Ordering::SeqCst) < 2 {
            if crate::time::now_ns() > deadline {
                kprintln!(
                    "aarch64-smp: fpu timeout done={}",
                    FPU_DONE.load(Ordering::SeqCst)
                );
                crate::boot::exit_qemu(0x11);
            }
            crate::sched::sleep::sleep_ns(1_000_000);
        }
        if FPU_FAILURES.load(Ordering::SeqCst) != 0 {
            kprintln!(
                "aarch64-smp: fpu state lost failures={}",
                FPU_FAILURES.load(Ordering::SeqCst)
            );
            crate::boot::exit_qemu(0x11);
        }
        kprintln!("aarch64-smp: fpu ok rounds={FPU_ROUNDS}");
        let online = super::online_cpus();
        tlb_shootdown_proof(online);
        if crate::cmdline::CmdLine::parse(crate::memory::paging::cmdline())
            .flag("s932-asid-rollover")
            && !super::asid_rollover::run(online)
        {
            crate::boot::exit_qemu(0x11);
        }
        let mut cpu = 1usize;
        while cpu < online {
            let seen = SEEN
                .get(cpu)
                .map_or(0, |value| value.load(Ordering::SeqCst));
            if seen == 0 {
                kprintln!("aarch64-smp: worker cpu={cpu} did not run");
                crate::boot::exit_qemu(0x11);
            }
            // Printed by the BSP: AP workers never touch the shared console lock.
            kprintln!("aarch64-smp: worker cpu={cpu} runs={seen}");
            cpu = cpu.saturating_add(1);
        }
        kprintln!("aarch64-smp: ok cpus={online} counter={total}");
        crate::boot::exit_qemu(0x10)
    }
}

/// `s932-asid-rollover=1`: prove that concurrent root switches and ASID rollover never reuse an
/// assignment that is still installed.
///
/// The kernel threads below install synthetic page-table roots. The kernel runs from the shared
/// TTBR1 half, so TTBR0 is never dereferenced here; the physical root only feeds the architectural
/// ASID assignment and the per-CPU publication. One worker per application processor installs a
/// fresh root, keeps it installed while the others keep switching, and reads every published
/// `(root, ASID)` pair. Two CPUs may share an ASID only for the same root. A rollover that
/// reclaims an assignment between its allocation and its publication makes another root install
/// that ASID while the first root is still installed, and the duplicate is reported as a failure.
///
/// Interrupts stay masked on the workers so the published pair names the root that is really
/// installed while it is checked. The monitor stays on the boot processor.
pub mod asid_rollover {
    use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    use crate::kprintln;
    use crate::sched;

    use super::MAX_CPUS;

    /// Runtime of the proof. The workers switch continuously; this is a measured bound, not a
    /// delay to reach a state.
    const RUN_NS: u64 = 20_000_000_000;
    /// How long the monitor waits for the workers to leave after it sets `STOP`.
    const JOIN_NS: u64 = 2_000_000_000;

    static START: AtomicBool = AtomicBool::new(false);
    static STOP: AtomicBool = AtomicBool::new(false);
    static FAIL: AtomicBool = AtomicBool::new(false);
    static DONE: AtomicU32 = AtomicU32::new(0);
    static SWITCHES: AtomicU64 = AtomicU64::new(0);
    /// First worker that saw a reclaimed lease, and the installed pair that was lost.
    static FAIL_CPU: AtomicU32 = AtomicU32::new(0);
    static FAIL_ROOT: AtomicU64 = AtomicU64::new(0);
    static FAIL_ASID: AtomicU32 = AtomicU32::new(0);

    pub fn run(online: usize) -> bool {
        let workers = online.saturating_sub(1).min(MAX_CPUS.saturating_sub(1));
        if workers < 2 {
            kprintln!("aarch64-smp: asid-rollover skipped cpus={online}");
            return true;
        }
        START.store(false, Ordering::Release);
        STOP.store(false, Ordering::Release);
        FAIL.store(false, Ordering::Release);
        DONE.store(0, Ordering::Release);
        let mut cpu = 1usize;
        while cpu <= workers {
            if let Err(error) = sched::spawn_kernel_on(cpu, "asid-rollover-worker", worker_entry) {
                kprintln!("aarch64-smp: asid-rollover spawn cpu={cpu} failed: {error:?}");
                return false;
            }
            cpu = cpu.saturating_add(1);
        }
        START.store(true, Ordering::Release);

        let deadline = crate::time::now_ns().saturating_add(RUN_NS);
        while crate::time::now_ns() < deadline
            && !FAIL.load(Ordering::Acquire)
            && (DONE.load(Ordering::Acquire) as usize) < workers
        {
            crate::sched::sleep::sleep_ns(1_000_000);
        }
        STOP.store(true, Ordering::Release);
        let join = crate::time::now_ns().saturating_add(JOIN_NS);
        while (DONE.load(Ordering::Acquire) as usize) < workers && crate::time::now_ns() < join {
            crate::sched::sleep::sleep_ns(1_000_000);
        }

        let switches = SWITCHES.load(Ordering::Acquire);
        let rollovers = crate::arch::mmu::asid_rollovers();
        let done = DONE.load(Ordering::Acquire) as usize;
        if FAIL.load(Ordering::Acquire) || done != workers {
            let cpu = FAIL_CPU.load(Ordering::Acquire);
            let root = FAIL_ROOT.load(Ordering::Acquire);
            let asid = FAIL_ASID.load(Ordering::Acquire);
            kprintln!(
                "aarch64-smp: asid-rollover failed done={done}/{workers} switches={switches} rollovers={rollovers} cpu={cpu} root={root:#x} asid={asid}"
            );
            return false;
        }
        kprintln!(
            "aarch64-smp: asid-rollover ok cpus={online} workers={workers} switches={switches} rollovers={rollovers}"
        );
        true
    }

    fn worker_entry() {
        let cpu = crate::sched::smp::percpu::this_cpu();
        let index = cpu.saturating_sub(1);
        let flags = save_and_disable_interrupts();
        while !START.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
        let mut trial = 0u64;
        let mut root = 0u64;
        let mut asid = 0u8;
        while !STOP.load(Ordering::Acquire) {
            // The currently installed root must still own its lease before we switch away from
            // it; a rollover that reclaimed it shows up here even without another CPU reusing it.
            if !owns(root, asid) {
                fail(cpu, root, asid);
                break;
            }
            root = synthetic_root(index, trial);
            trial = trial.saturating_add(1);
            crate::arch::mmu::switch_ttbr0(root, 0);
            asid = crate::arch::mmu::current_asid(cpu);
            SWITCHES.fetch_add(1, Ordering::Relaxed);
            // And the new assignment must still own the ASID that was just installed.
            if !owns(root, asid) {
                fail(cpu, root, asid);
                break;
            }
        }
        if let Some(empty) = crate::memory::paging::empty_user_root() {
            crate::arch::mmu::switch_ttbr0(empty.0, 0);
        }
        restore_interrupts(flags);
        DONE.fetch_add(1, Ordering::AcqRel);
        sched::exit_thread(0)
    }

    /// A fresh synthetic root per switch; distinct for every worker and every trial.
    ///
    /// The root is never dereferenced: the kernel runs from TTBR1 and no user address is touched.
    fn synthetic_root(index: usize, trial: u64) -> u64 {
        0x0000_0000_4000_0000u64
            .saturating_add(((index as u64).saturating_add(1)) << 24)
            .saturating_add(trial << 12)
    }

    /// True when the installed `(root, asid)` lease is still owned by `root`.
    fn owns(root: u64, asid: u8) -> bool {
        root == 0 || asid == 0 || crate::arch::mmu::asid_ownership_intact(root, asid)
    }

    fn fail(cpu: usize, root: u64, asid: u8) {
        if !FAIL.swap(true, Ordering::AcqRel) {
            FAIL_CPU.store(cpu as u32, Ordering::Release);
            FAIL_ROOT.store(root, Ordering::Release);
            FAIL_ASID.store(u32::from(asid), Ordering::Release);
        }
        STOP.store(true, Ordering::Release);
    }

    fn save_and_disable_interrupts() -> u64 {
        let flags: u64;
        // SAFETY: DAIF is an EL1 system register; the paired restore writes the saved value.
        unsafe {
            core::arch::asm!(
                "mrs {flags}, daif",
                "msr daifset, #0xf",
                flags = out(reg) flags,
                options(nomem, nostack, preserves_flags),
            );
        }
        flags
    }

    fn restore_interrupts(flags: u64) {
        // SAFETY: the value was captured by `save_and_disable_interrupts` on this CPU.
        unsafe {
            core::arch::asm!(
                "msr daif, {flags}",
                flags = in(reg) flags,
                options(nomem, nostack, preserves_flags),
            );
        }
    }
}
