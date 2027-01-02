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
    static FAULT_PHASE: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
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

    /// Record a page-fault diagnostic stage on this CPU.
    #[inline]
    pub fn note_page_fault_phase(phase: u64) {
        if let Some(slot) = FAULT_PHASE.get(this_cpu()) {
            slot.store(u32::try_from(phase).unwrap_or(u32::MAX), Ordering::Relaxed);
        }
    }

    /// Read the page-fault diagnostic stage of `cpu`.
    #[inline]
    pub fn page_fault_phase(cpu: usize) -> u64 {
        FAULT_PHASE
            .get(cpu)
            .map(|slot| u64::from(slot.load(Ordering::Relaxed)))
            .unwrap_or(0)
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
    use crate::memory::frame;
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
    /// ASID of the published known user root; 0 selects the all-ASID fallback.
    static ROOT_ASID: AtomicU64 = AtomicU64::new(0);
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    static PENDING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static RETIREMENT_MAILBOXES: [frame::RetirementTraceMailbox; MAX_CPUS] =
        [const { frame::RetirementTraceMailbox::new() }; MAX_CPUS];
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
    /// The local CPU is always flushed. When the caller runs the changed root, the range targets
    /// that root's generation-owned ASID; an unknown or different root uses the all-ASID walk.
    /// Remote CPUs that can hold a translation of the range
    /// receive one SGI and acknowledge after executing the invalidation. The set is the CPUs
    /// whose published TTBR0 names the shooter's user root, i.e. the CPUs running the address
    /// space being changed: FreeBSD `pm_active` and NetBSD `pm_cpus` keep the same set. The
    /// broadcast `tlbi` already covers every CPU; the acknowledgement is the quiesce that says
    /// the target can no longer use an older translation. A CPU that later switches to the
    /// address space keeps the same generation-owned ASID, so an inactive CPU cannot resurrect a
    /// stale entry for a different root. A target that misses the 100 ms diagnostic is reported with its
    /// sequence; a target that is still silent at the [`ACK_HOLD_NS`] bound is reported with a
    /// release line and makes the call return `false`, so the caller leaks the frames instead of
    /// recycling them.
    #[track_caller]
    pub fn flush_range(start: u64, len: u64) -> bool {
        flush_range_for_root(0, start, len)
    }

    /// Invalidate `start..start + len` in the address space rooted at `root`.
    ///
    /// `root == 0` means the caller does not know the address space; the shooter's own user root
    /// is used when it has one, and every CPU is targeted for a kernel context.
    #[track_caller]
    pub fn flush_range_for_root(root: u64, start: u64, len: u64) -> bool {
        debug_assert!(
            !crate::sched::smp::percpu::unmap_lock_held(),
            "TLB shootdown while holding the address-space lock"
        );
        if len == 0 {
            return true;
        }
        // ARMv8-A requires the page-table stores to be visible before TLBI (DSB ISHST is also
        // inside tlb_flush_range_asid); keep the publication explicit at this boundary.
        core::sync::atomic::fence(Ordering::SeqCst);
        let trace_context = frame::current_retirement_trace_context();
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
        // A root that is running here owns the ASID installed on this CPU for the whole
        // generation, so the range can target that ASID instead of every ASID. A different or
        // unknown root keeps the all-ASID fallback.
        let local_asid = if by_root && target_root != 0 && target_root == local_root {
            crate::arch::mmu::current_asid(me)
        } else {
            0
        };
        crate::arch::mmu::tlb_flush_range_asid(start, len, local_asid);
        frame::record_retirement_event(
            trace_context,
            frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
            frame::RetirementEventKind::Invalidation,
            start,
        );
        if online <= 1 {
            return true;
        }

        let _guard = ActiveGuard::acquire();
        let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        ADDRESS.store(start, Ordering::SeqCst);
        LENGTH.store(len, Ordering::SeqCst);
        ROOT_ASID.store(u64::from(local_asid), Ordering::SeqCst);

        let target_mask = if by_root && target_root != 0 {
            crate::memory::root_lifecycle::ROOT_LIFECYCLE.root_target_mask(target_root)
        } else {
            u64::MAX
        };
        let mut targeted = [false; MAX_CPUS];
        let mut cpu = 0usize;
        while cpu < online {
            let bit = 1u64
                .checked_shl(u32::try_from(cpu).unwrap_or(u32::MAX))
                .unwrap_or(0);
            let cpu_root = if by_root && target_mask & bit != 0 {
                target_root
            } else {
                0
            };
            let target = crate::memory::protect_complete::targets_cpu(
                by_root,
                target_root,
                cpu_root,
                cpu == me,
            );
            if let Some(slot) = targeted.get_mut(cpu) {
                *slot = target;
            }
            if target {
                if let Some(mailbox) = RETIREMENT_MAILBOXES.get(cpu) {
                    mailbox.store(trace_context, sequence);
                }
                if let Some(acked) = ACKED.get(cpu) {
                    acked.store(0, Ordering::SeqCst);
                }
                // Publish the target evidence before PENDING makes the request visible to an
                // older or newly arriving delivery, matching the x86-64 publication ordering.
                frame::record_retirement_target_event(
                    trace_context,
                    frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
                    frame::RetirementEventKind::TargetSnapshot,
                    sequence,
                    cpu as u64,
                );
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
        let mut delayed = None;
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
                while !acknowledgement_observed(cpu, sequence, trace_context, acked) {
                    let now = time::now_ns();
                    if wait.past_diagnostic(now) && delayed.is_none() {
                        // The target is late. Keep the request published so a target that takes
                        // the SGI later still invalidates its own TLB, and report the sequence.
                        delayed = Some((cpu, running(me), running(cpu)));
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
        if all_acked {
            // Acquire the completed acknowledgements (each follows DSB ISH + ISB) before the
            // caller can return detached frames to the physical allocator.
            core::sync::atomic::fence(Ordering::SeqCst);
        }
        // Keep extra console output out of the serialized acknowledgement wait.
        drop(_guard);
        if let Some((cpu, sender, target)) = delayed {
            let site = core::panic::Location::caller();
            let file = site.file().rsplit('/').next().unwrap_or("?");
            kprintln!(
                "aarch64-smp: tlb context seq={sequence} completed={all_acked} site={file}:{} bytes={len} sender={me}:{sender:?} target={cpu}:{target:?}",
                site.line()
            );
        }
        all_acked
    }

    // Sample (pid, tid, syscall, scheduler switches) under the scheduler's
    // existing slot guard. Never wait for a stalled CPU, follow a raw thread
    // pointer, or print addresses. None means the slot was busy or empty.
    #[cold]
    fn running(cpu: usize) -> Option<(u64, u32, u64, u64, u64)> {
        let _critical = crate::sync::critical();
        let slot = crate::sched::try_lock_cpu(cpu)?;
        let state = slot.as_ref()?;
        let thread = state.current.as_ref()?;
        Some((
            thread.process.id,
            thread.tid,
            thread.observed_syscall.load(Ordering::Relaxed),
            state.switches,
            percpu::page_fault_phase(cpu),
        ))
    }

    /// Record the shooter's successful observation before the caller can release any frames.
    fn acknowledgement_observed(
        cpu: usize,
        sequence: u64,
        trace_context: frame::RetirementTraceContext,
        acked: &AtomicU64,
    ) -> bool {
        if acked.load(Ordering::SeqCst) != sequence {
            return false;
        }
        frame::record_retirement_target_event(
            trace_context,
            frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
            frame::RetirementEventKind::Acknowledgement,
            sequence,
            cpu as u64,
        );
        true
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
        let asid = ROOT_ASID.load(Ordering::SeqCst) as u8;
        let trace_context = RETIREMENT_MAILBOXES
            .get(cpu)
            .and_then(|mailbox| mailbox.load(sequence));
        crate::arch::mmu::tlb_flush_range_asid(start, len, asid);
        let Some(trace_context) = trace_context else {
            // The captured flush still completes, but a replacement request must not inherit this
            // handler's sequence or operation identity.
            return;
        };
        if last.is_some_and(|value| value.load(Ordering::SeqCst) == sequence) {
            // Another delivery completed the request during context capture; one witness suffices.
            return;
        }
        frame::record_retirement_target_event(
            trace_context,
            frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
            frame::RetirementEventKind::Invalidation,
            sequence,
            cpu as u64,
        );
        // Acknowledge only after TLBI completion (DSB ISH + ISB inside the flush helper).
        core::sync::atomic::fence(Ordering::SeqCst);
        if let Some(counter) = FLUSHES.get(cpu) {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        // The invalidation record above precedes completion. The shooter records its correlated
        // acknowledgement in `acknowledgement_observed` before returning success.
        if let Some(slot) = last {
            slot.store(sequence, Ordering::SeqCst);
        }
        if let Some(acked) = ACKED.get(cpu) {
            acked.store(sequence, Ordering::SeqCst);
        }
        frame::test_ack_signal_pause_point();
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
        for cpu in 0..online {
            if sched::observe::read(cpu).is_none() {
                kprintln!("aarch64-smp: timer failed on cpu {cpu}");
                crate::boot::exit_qemu(0x11);
            }
        }
        kprintln!("aarch64-smp: timer ticks observed on {online} cpus");
        tlb_shootdown_proof(online);
        if crate::cmdline::CmdLine::parse(crate::memory::paging::cmdline())
            .flag("s932-asid-rollover")
            && !super::asid_rollover::run(online)
        {
            crate::boot::exit_qemu(0x11);
        }
        if crate::cmdline::CmdLine::parse(crate::memory::paging::cmdline()).flag("s958-tlb-cost")
            && !super::tlb_cost::run(online)
        {
            crate::boot::exit_qemu(0x11);
        }
        let mut cpu = 0usize;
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
    const ROOT_POOL: usize = 280;
    const ROOT_POOL_MOD: u64 = 280;
    static ROOT_TOKENS: [AtomicU64; ROOT_POOL] = [const { AtomicU64::new(0) }; ROOT_POOL];

    pub fn run(online: usize) -> bool {
        for index in 0..ROOT_POOL {
            let root = synthetic_root(index);
            let Ok(token) = crate::memory::root_lifecycle::ROOT_LIFECYCLE.register_root(root)
            else {
                kprintln!("aarch64-smp: asid-rollover root registration failed");
                return false;
            };
            if let Some(slot) = ROOT_TOKENS.get(index) {
                slot.store(token.raw(), Ordering::Release);
            }
        }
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
            let pool_index = usize::try_from(trial.wrapping_rem(ROOT_POOL_MOD)).unwrap_or(0);
            trial = trial.saturating_add(1);
            root = synthetic_root(pool_index);
            let token = ROOT_TOKENS
                .get(pool_index)
                .map(|slot| {
                    crate::memory::root_lifecycle::RootIncarnation::from_raw(
                        slot.load(Ordering::Acquire),
                    )
                })
                .unwrap_or(crate::memory::root_lifecycle::RootIncarnation::NONE);
            if !crate::arch::mmu::switch_ttbr0(root, token, 0) {
                fail(cpu, root, asid);
                break;
            }
            asid = crate::arch::mmu::current_asid(cpu);
            SWITCHES.fetch_add(1, Ordering::Relaxed);
            // And the new assignment must still own the ASID that was just installed.
            if !owns(root, asid) {
                fail(cpu, root, asid);
                break;
            }
        }
        if let (Some(empty), Some(empty_incarnation)) = (
            crate::memory::paging::empty_user_root(),
            crate::memory::paging::empty_user_root_incarnation(),
        ) {
            let _ = crate::arch::mmu::switch_ttbr0(empty.0, empty_incarnation, 0);
        }
        restore_interrupts(flags);
        DONE.fetch_add(1, Ordering::AcqRel);
        sched::exit_thread(0)
    }

    /// A synthetic root from the bounded registered pool.
    ///
    /// The root is never dereferenced: the kernel runs from TTBR1 and no user address is touched.
    /// The range stays above QEMU's RAM so a synthetic root cannot collide with a live boot or
    /// address-space root as the kernel image layout changes.
    fn synthetic_root(index: usize) -> u64 {
        0x0000_0003_0000_0000u64.saturating_add((index as u64).saturating_mul(4096))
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

/// `s958-tlb-cost=1`: measure the aarch64 switch and invalidation cost on four CPUs.
///
/// The row keeps one synthetic root installed on the monitor and every application processor,
/// then measures three matched-CPU phases:
///
/// * one-page shootdowns (ASID ownership, target selection and remote completion),
/// * a 64-page shootdown (the per-page all-ASID walk),
/// * repeated root switches long enough to cross several ASID generations.
///
/// The pass condition is structural, not a wall-clock threshold: a switch must not invalidate an
/// ASID that ownership already protects, and a known-root range must invalidate that ASID rather
/// than walk every ASID. The p50/p95/p99 samples are recorded for the ticket's measured row.
pub mod tlb_cost {
    use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    use crate::arch::mmu::{self, TlbCostCounters};
    use crate::kprintln;
    use crate::sched;
    use crate::time;

    use super::MAX_CPUS;

    /// Synthetic TTBR0 root shared by the monitor and the application processors.
    const ROOT: u64 = 0x0000_0000_5000_0000;
    /// Base user virtual address used by the flush phases; no page is touched.
    const VA_BASE: u64 = 0x0000_0000_6000_0000;
    const PAGE_SIZE: u64 = 4096;
    const ONE_PAGE_SAMPLES: usize = 128;
    const BULK_SAMPLES: usize = 128;
    const BULK_PAGES: u64 = 256;
    const SWITCH_SAMPLES: usize = 1024;
    const READY_NS: u64 = 5_000_000_000;
    const JOIN_NS: u64 = 2_000_000_000;

    static START: AtomicBool = AtomicBool::new(false);
    static STOP: AtomicBool = AtomicBool::new(false);
    static READY: AtomicU32 = AtomicU32::new(0);
    static DONE: AtomicU32 = AtomicU32::new(0);
    const ROOT_POOL: usize = 280;
    static ROOT_TOKEN: AtomicU64 = AtomicU64::new(0);
    static ROOT_TOKENS: [AtomicU64; ROOT_POOL] = [const { AtomicU64::new(0) }; ROOT_POOL];

    pub fn run(online: usize) -> bool {
        if online < 4 {
            kprintln!("aarch64-smp: tlb-cost skipped cpus={online}");
            return true;
        }
        let workers = online.saturating_sub(1).min(MAX_CPUS.saturating_sub(1));
        START.store(false, Ordering::Release);
        STOP.store(false, Ordering::Release);
        READY.store(0, Ordering::Release);
        DONE.store(0, Ordering::Release);
        let Ok(root_token) = crate::memory::root_lifecycle::ROOT_LIFECYCLE.register_root(ROOT)
        else {
            kprintln!("aarch64-smp: tlb-cost root registration failed");
            return false;
        };
        ROOT_TOKEN.store(root_token.raw(), Ordering::Release);
        for index in 0..ROOT_POOL {
            let root = synthetic_root(index);
            let Ok(token) = crate::memory::root_lifecycle::ROOT_LIFECYCLE.register_root(root)
            else {
                kprintln!("aarch64-smp: tlb-cost pool registration failed");
                return false;
            };
            if let Some(slot) = ROOT_TOKENS.get(index) {
                slot.store(token.raw(), Ordering::Release);
            }
        }

        let mut cpu = 1usize;
        while cpu <= workers {
            if let Err(error) = sched::spawn_kernel_on(cpu, "tlb-cost-worker", worker_entry) {
                kprintln!("aarch64-smp: tlb-cost spawn cpu={cpu} failed: {error:?}");
                return false;
            }
            cpu = cpu.saturating_add(1);
        }
        START.store(true, Ordering::Release);

        let ready_deadline = time::now_ns().saturating_add(READY_NS);
        while READY.load(Ordering::Acquire) < workers as u32 {
            if time::now_ns() > ready_deadline {
                kprintln!(
                    "aarch64-smp: tlb-cost failed ready={} workers={workers}",
                    READY.load(Ordering::Acquire)
                );
                STOP.store(true, Ordering::Release);
                return false;
            }
            sched::sleep::sleep_ns(1_000_000);
        }
        cpu = 1;
        while cpu <= workers {
            if mmu::current_user_root(cpu) != ROOT {
                kprintln!(
                    "aarch64-smp: tlb-cost failed cpu={cpu} root={:#x}",
                    mmu::current_user_root(cpu)
                );
                STOP.store(true, Ordering::Release);
                return false;
            }
            cpu = cpu.saturating_add(1);
        }

        let root_token = crate::memory::root_lifecycle::RootIncarnation::from_raw(
            ROOT_TOKEN.load(Ordering::Acquire),
        );
        if !mmu::switch_ttbr0(ROOT, root_token, 0) {
            return false;
        }
        let one_before = mmu::tlb_cost_counters();
        let remote_before = remote_completions(online);
        let mut one_samples = [0u64; ONE_PAGE_SAMPLES];
        let mut one_ok = true;
        let mut sample = 0usize;
        while sample < ONE_PAGE_SAMPLES {
            let start = time::now_ns();
            let address = VA_BASE.saturating_add((sample as u64).saturating_mul(PAGE_SIZE));
            let completed = super::shootdown::flush_range_for_root(ROOT, address, PAGE_SIZE);
            if let Some(slot) = one_samples.get_mut(sample) {
                *slot = time::now_ns().saturating_sub(start);
            }
            one_ok &= completed;
            sample = sample.saturating_add(1);
        }
        let one_after = mmu::tlb_cost_counters();
        let remote_after_one = remote_completions(online);

        let bulk_before = mmu::tlb_cost_counters();
        let mut bulk_samples = [0u64; BULK_SAMPLES];
        let mut bulk_ok = true;
        sample = 0;
        while sample < BULK_SAMPLES {
            let start = time::now_ns();
            let address = VA_BASE
                .saturating_add(0x0010_0000)
                .saturating_add((sample as u64).saturating_mul(BULK_PAGES * PAGE_SIZE));
            let completed =
                super::shootdown::flush_range_for_root(ROOT, address, BULK_PAGES * PAGE_SIZE);
            if let Some(slot) = bulk_samples.get_mut(sample) {
                *slot = time::now_ns().saturating_sub(start);
            }
            bulk_ok &= completed;
            sample = sample.saturating_add(1);
        }
        let bulk_after = mmu::tlb_cost_counters();
        let remote_after_bulk = remote_completions(online);

        let switch_before = mmu::tlb_cost_counters();
        let rollover_before = mmu::asid_rollovers();
        let mut switch_samples = [0u64; SWITCH_SAMPLES];
        {
            let _critical = crate::sync::critical();
            sample = 0;
            while sample < SWITCH_SAMPLES {
                let start = time::now_ns();
                let pool_index = sample.wrapping_rem(ROOT_POOL);
                let token = ROOT_TOKENS
                    .get(pool_index)
                    .map(|slot| {
                        crate::memory::root_lifecycle::RootIncarnation::from_raw(
                            slot.load(Ordering::Acquire),
                        )
                    })
                    .unwrap_or(crate::memory::root_lifecycle::RootIncarnation::NONE);
                let _ = mmu::switch_ttbr0(synthetic_root(pool_index), token, 0);
                if let Some(slot) = switch_samples.get_mut(sample) {
                    *slot = time::now_ns().saturating_sub(start);
                }
                sample = sample.saturating_add(1);
            }
        }
        let switch_after = mmu::tlb_cost_counters();
        let rollover_delta = mmu::asid_rollovers().saturating_sub(rollover_before);

        restore_empty_root();
        STOP.store(true, Ordering::Release);
        let join_deadline = time::now_ns().saturating_add(JOIN_NS);
        while DONE.load(Ordering::Acquire) < workers as u32 && time::now_ns() < join_deadline {
            sched::sleep::sleep_ns(1_000_000);
        }

        let one = counter_delta(one_after, one_before);
        let bulk = counter_delta(bulk_after, bulk_before);
        let switch = counter_delta(switch_after, switch_before);
        let remote_one = remote_after_one.saturating_sub(remote_before);
        let remote_bulk = remote_after_bulk.saturating_sub(remote_after_one);
        let expected_one_remote = (ONE_PAGE_SAMPLES as u64).saturating_mul(workers as u64);
        let expected_bulk_remote = (BULK_SAMPLES as u64).saturating_mul(workers as u64);

        let (one_p50, one_p95, one_p99, one_max) = stats(&mut one_samples);
        kprintln!(
            "aarch64-smp: tlb-cost one-page cpus={online} samples={ONE_PAGE_SAMPLES} asid-invalidations={} all-asid-pages={} asid-pages={} asid-bulk={} remote-completions={} p50={one_p50} p95={one_p95} p99={one_p99} max={one_max}",
            one.asid_invalidations,
            one.all_asid_pages,
            one.asid_pages,
            one.asid_flushes,
            remote_one
        );
        let (bulk_p50, bulk_p95, bulk_p99, bulk_max) = stats(&mut bulk_samples);
        kprintln!(
            "aarch64-smp: tlb-cost multi-page cpus={online} pages={BULK_PAGES} samples={BULK_SAMPLES} asid-invalidations={} all-asid-pages={} asid-pages={} asid-bulk={} remote-completions={} p50={bulk_p50} p95={bulk_p95} p99={bulk_p99} max={bulk_max}",
            bulk.asid_invalidations,
            bulk.all_asid_pages,
            bulk.asid_pages,
            bulk.asid_flushes,
            remote_bulk
        );
        let (switch_p50, switch_p95, switch_p99, switch_max) = stats(&mut switch_samples);
        kprintln!(
            "aarch64-smp: tlb-cost rollover cpus={online} switches={SWITCH_SAMPLES} rollovers={rollover_delta} asid-invalidations={} all-flushes={} p50={switch_p50} p95={switch_p95} p99={switch_p99} max={switch_max}",
            switch.asid_invalidations,
            switch.all_flushes
        );

        let expected_one_pages = (ONE_PAGE_SAMPLES as u64).saturating_mul(online as u64);
        let expected_bulk_flushes = (BULK_SAMPLES as u64).saturating_mul(online as u64);
        let page_counts_ok = one.asid_pages == expected_one_pages
            && one.asid_flushes == 0
            && bulk.asid_pages == 0
            && bulk.asid_flushes == expected_bulk_flushes
            && one.all_asid_pages == 0
            && bulk.all_asid_pages == 0;
        let completion_ok =
            remote_one == expected_one_remote && remote_bulk == expected_bulk_remote;
        let switch_ok = switch.asid_invalidations == 0
            && switch.switches == SWITCH_SAMPLES as u64
            && rollover_delta > 0;
        if !one_ok || !bulk_ok || !page_counts_ok || !completion_ok || !switch_ok {
            kprintln!(
                "aarch64-smp: tlb-cost failed one-ok={one_ok} bulk-ok={bulk_ok} pages-ok={page_counts_ok} completion-ok={completion_ok} switch-ok={switch_ok} one-asid-pages={} bulk-asid-pages={} one-asid-bulk={} bulk-asid-bulk={} one-all-asid-pages={} bulk-all-asid-pages={} switch-invalidations={}",
                one.asid_pages,
                bulk.asid_pages,
                one.asid_flushes,
                bulk.asid_flushes,
                one.all_asid_pages,
                bulk.all_asid_pages,
                switch.asid_invalidations
            );
            return false;
        }
        kprintln!(
            "aarch64-smp: tlb-cost ok cpus={online} one-asid-pages={expected_one_pages} multi-asid-bulk={expected_bulk_flushes} rollovers={rollover_delta} remote-completions={}",
            remote_one.saturating_add(remote_bulk)
        );
        true
    }

    fn worker_entry() {
        while !START.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
        let token = crate::memory::root_lifecycle::RootIncarnation::from_raw(
            ROOT_TOKEN.load(Ordering::Acquire),
        );
        let _ = mmu::switch_ttbr0(ROOT, token, 0);
        READY.fetch_add(1, Ordering::AcqRel);
        while !STOP.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
        restore_empty_root();
        DONE.fetch_add(1, Ordering::AcqRel);
        sched::exit_thread(0)
    }

    fn restore_empty_root() {
        if let (Some(root), Some(incarnation)) = (
            crate::memory::paging::empty_user_root(),
            crate::memory::paging::empty_user_root_incarnation(),
        ) {
            let _ = mmu::switch_ttbr0(root.0, incarnation, 0);
        }
    }

    fn synthetic_root(sample: usize) -> u64 {
        0x0000_0000_8000_0000u64.saturating_add((sample as u64).saturating_mul(PAGE_SIZE))
    }

    fn remote_completions(online: usize) -> u64 {
        let mut total = 0u64;
        let mut cpu = 1usize;
        while cpu < online {
            total = total.saturating_add(super::shootdown::flush_count(cpu));
            cpu = cpu.saturating_add(1);
        }
        total
    }

    fn counter_delta(after: TlbCostCounters, before: TlbCostCounters) -> TlbCostCounters {
        TlbCostCounters {
            switches: after.switches.saturating_sub(before.switches),
            asid_invalidations: after
                .asid_invalidations
                .saturating_sub(before.asid_invalidations),
            all_asid_pages: after.all_asid_pages.saturating_sub(before.all_asid_pages),
            asid_pages: after.asid_pages.saturating_sub(before.asid_pages),
            asid_flushes: after.asid_flushes.saturating_sub(before.asid_flushes),
            all_flushes: after.all_flushes.saturating_sub(before.all_flushes),
        }
    }

    fn stats(samples: &mut [u64]) -> (u64, u64, u64, u64) {
        samples.sort_unstable();
        let max = samples.last().copied().unwrap_or(0);
        (
            percentile(samples, 50),
            percentile(samples, 95),
            percentile(samples, 99),
            max,
        )
    }

    fn percentile(samples: &[u64], percent: u8) -> u64 {
        if samples.is_empty() {
            return 0;
        }
        let rank = samples
            .len()
            .saturating_mul(usize::from(percent))
            .div_ceil(100);
        samples
            .get(rank.saturating_sub(1).min(samples.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0)
    }
}
