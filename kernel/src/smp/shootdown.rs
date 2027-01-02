// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Cross-CPU TLB shootdown.
//!
//! The S24 address-space code calls [`flush_range`] after changing user page tables. The local CPU
//! has already executed `invlpg` through the mapper; this module publishes the range, sends the
//! TLB IPI to every other online CPU and waits for each acknowledgement. A single global sequence
//! number serialises shootdowns.
//!
//! Every index is bounded by `online_cpus() <= MAX_CPUS`, so the fixed per-CPU arrays are safe.
//!
//! # Delivery
//!
//! The fixed TLB IPI is the primary delivery, matching DragonFly `pmap_inval_smp`'s one
//! invalidation IPI to the pmap's active CPUs. A targeted CPU that was in a user context gets
//! that IPI alone. The NMI is Raven's non-maskable fallback: it is sent immediately to a CPU in
//! kernel or page-fault context (which may hold an IF=0 section), and to a user CPU that has not
//! acknowledged inside [`NMI_FALLBACK_NS`]. Both deliveries stay pending/idempotent and every
//! target still has to acknowledge, so the completion proof is unchanged.
//!
//! # Locking and interrupt contract
//!
//! * The caller may hold any address-space lock, but must not hold the scheduler's per-CPU slot
//!   lock or the wait-queue lock: the IPI handler only touches this module's atomics and executes
//!   `invlpg`, so it has no dependency on those.
//! * One active request is protected by [`ActiveGuard`], not an IRQ-masked spinlock. A second
//!   shooter waits with interrupts enabled, so a target that is spinning on an address-space
//!   lock can still take the TLB IPI. The guard masks interrupts only while publishing/clearing
//!   the active request and restores the caller's original IF on drop.
//! * A CPU is a target only while its published CR3 names the changed root: FreeBSD
//!   `sys/amd64/amd64/mp_machdep.c::smp_targeted_tlb_shootdown_native` copies the pmap's active
//!   CPU mask before it signals. The local CPU is always flushed; a CPU that later switches to
//!   another root drops its old non-global entries in the `mov cr3` itself.
//! * Every target must acknowledge before the shooter proceeds. A fixed TLB IPI that cannot be
//!   taken is covered by the NMI fallback, and the IPI stays pending in the target's local APIC
//!   if the NMI is blocked or lost, so neither delivery can lose the invalidation. The
//!   100 ms deadline is diagnostic: a late acknowledgement inside the hold bound is still
//!   accepted. After the hold bound the request fails terminally and returns `false`; the target
//!   sequence stays published so a late IPI still invalidates. A timeout is never permission to
//!   reuse the frames. The `s34-tlb-fail` fault injection keeps the historical bounded-timeout
//!   failure path for its mutation test.
//!
//! Memory ordering: the shooter stores the range and the per-CPU pending sequence with
//! `SeqCst` before sending the IPI; the handler loads the pending sequence and the range with
//! `SeqCst`, executes `invlpg`, then stores the acknowledgement with `SeqCst`. The shooter's
//! acknowledgement/flush-generation load is `SeqCst`, so the flush happens before the page
//! tables are reused. The handler records target-correlated invalidation before publishing
//! `LAST` or `ACKED`. The shooter accepts either as completion and records that observation for
//! the same target and sequence before returning success, so release cannot outrun its evidence.
//!
//! # Fault injection
//!
//! The `s34-tlb-fail` boot flag arms a one-shot injection: the next shootdown skips one remote
//! delivery (both NMI and fixed IPI), waits out the normal deadline, logs the timeout and
//! returns `false`.  It exists to test the timeout path under SMP load; it never fires unless
//! the flag is present.
//!
//! The `s209-tlb-ack-order` boot flag arms a one-shot ordering injection: one target delays its
//! acknowledgement and the shooter is stalled across the diagnostic deadline, reproducing a
//! descheduling between the acknowledgement test and the deadline check. The same flag is what
//! proves the post-deadline re-read; it never fires unless the flag is present.

#![allow(clippy::indexing_slicing)]

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};

use crate::arch::x86_64::{ap_start, ipi};
use crate::kprintln;
use crate::memory::frame;
use crate::memory::protect_complete::{TlbWait, targets_cpu};
use crate::sched::smp::percpu;
use crate::time;

use super::MAX_CPUS;

/// Diagnostic acknowledgement delay: a still-silent target is reported once.
const STALL_REPORT_NS: u64 = 100_000_000;
/// How long a shooter waits for a target before it fails terminally.
///
/// The bound matches the aarch64 hold bound. It is far above every resolved late
/// acknowledgement in the recorded runs while a target that cannot take the delivery never
/// answers at all; the caller then keeps the frames instead of reusing them.
const ACK_HOLD_NS: u64 = 1_000_000_000;
/// Grace after which a targeted user CPU that has not acknowledged gets the NMI fallback.
///
/// The fixed IPI is the primary delivery, matching DragonFly `pmap_inval_smp`'s single
/// invalidation IPI to the pmap's active CPUs. A CPU that was in user context when the request
/// was published can still enter an IF=0 section before it takes the IPI; the NMI keeps Raven's
/// non-maskable guarantee without paying an NMI on every normal shootdown. The value is above the
/// measured guest acknowledgement p99 (see the S957 cost row) and still below the 100 ms
/// diagnostic and the 1 s hold bound, so a genuinely stuck target fails terminally instead of
/// being hidden.
const NMI_FALLBACK_NS: u64 = 50_000_000;
/// Remote CPUs targeted by every shootdown (self-test and accounting).
static TARGETS: AtomicU64 = AtomicU64::new(0);

/// One active shootdown. The shooter waits for it with interrupts enabled.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Serialises shootdowns without masking interrupts while waiting for the active slot.
struct ActiveGuard {
    flags: u64,
}

impl ActiveGuard {
    fn acquire() -> Self {
        let flags = ap_start::save_and_disable_local_interrupts();
        percpu::preempt_inc();
        loop {
            if !ACTIVE.swap(true, Ordering::Acquire) {
                break;
            }
            // A waiter must be able to take the active request's TLB IPI.
            ap_start::enable_local_interrupts();
            while ACTIVE.load(Ordering::Acquire) {
                core::hint::spin_loop();
            }
            ap_start::disable_local_interrupts();
        }
        Self { flags }
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
        percpu::preempt_dec();
        ap_start::restore_local_interrupts(self.flags);
    }
}
/// One-shot TLB failure injection (`s34-tlb-fail`): skip one remote IPI.
static INJECT_FAILURE: AtomicUsize = AtomicUsize::new(0);
static ADDRESS: AtomicU64 = AtomicU64::new(0);
static LENGTH: AtomicU64 = AtomicU64::new(0);
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static PENDING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static RETIREMENT_MAILBOXES: [frame::RetirementTraceMailbox; MAX_CPUS] =
    [const { frame::RetirementTraceMailbox::new() }; MAX_CPUS];
static ACKED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static LAST: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static LAST_TIME: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static FLUSHES: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Selftest hook: skip the NMI for one target, leaving the fixed IPI as the only delivery.
static DROP_NMI: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Selftest hook: delay one target's acknowledgement inside the NMI handler.
static ACK_DELAY_NS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// One-shot ack-order injection (`s209-tlb-ack-order`): stall the shooter across the deadline.
static INJECT_ACK_ORDER: AtomicBool = AtomicBool::new(false);
/// VF-13 `vm/fault-token` TLB-failure row: fail one flush covering the fixture's TLB VA.
static VF13_TLB_FAILED: AtomicBool = AtomicBool::new(false);
/// The VF-13 fixture's dedicated TLB-failure VA; failure is armed only by `s17-vf13-token`.
const VF13_TLB_VA: u64 = 0x7000_0000;
/// `s957-tlb-cost` boot flag: emit one delivery/completion row per shootdown.
static COST_REPORT: AtomicBool = AtomicBool::new(false);
/// Target acknowledgement delay used by the ack-order injection; well inside the deadline.
const ACK_ORDER_DELAY_NS: u64 = 20_000_000;
/// Shooter stall used by the ack-order injection; past the 100 ms diagnostic deadline.
const ACK_ORDER_STALL_NS: u64 = 10_000_000;

/// Arm the one-shot timeout injection used by the `concurrency-stress` test and read the
/// ack-order boot flag. Called once from `smp::after_enable_interrupts`.
pub fn set_failure_injection(enabled: bool) {
    INJECT_FAILURE.store(usize::from(enabled), Ordering::Release);
    let cmdline = crate::cmdline::CmdLine::parse(crate::memory::paging::cmdline());
    INJECT_ACK_ORDER.store(cmdline.flag("s209-tlb-ack-order"), Ordering::Release);
    COST_REPORT.store(cmdline.flag("s957-tlb-cost"), Ordering::Release);
}

/// Selftest hook: drop the NMI delivery to `cpu` once, so only the fixed IPI can complete it.
pub fn arm_nmi_drop(cpu: usize) {
    if let Some(slot) = DROP_NMI.get(cpu) {
        slot.store(true, Ordering::Release);
    }
}

/// Selftest hook: delay `cpu`'s acknowledgement by `delay_ns` inside the next handler.
pub fn arm_ack_delay(cpu: usize, delay_ns: u64) {
    if let Some(slot) = ACK_DELAY_NS.get(cpu) {
        slot.store(delay_ns, Ordering::Release);
    }
}

// Deterministic delivery-order regressions. These hooks are inert unless explicitly armed by the
// KM01 selftest and, for publication pausing, while retirement tracing is enabled.
static TEST_PUBLICATION_ARMED: AtomicBool = AtomicBool::new(false);
static TEST_PUBLICATION_CPU: AtomicU64 = AtomicU64::new(0);
static TEST_PUBLICATION_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TEST_PUBLICATION_REACHED: AtomicBool = AtomicBool::new(false);
static TEST_PUBLICATION_OBSERVED: AtomicBool = AtomicBool::new(false);
static TEST_PUBLICATION_RESUME: AtomicBool = AtomicBool::new(true);

pub(crate) fn test_reset_publication_pause() {
    TEST_PUBLICATION_ARMED.store(false, Ordering::Release);
    TEST_PUBLICATION_CPU.store(0, Ordering::Release);
    TEST_PUBLICATION_SEQUENCE.store(0, Ordering::Release);
    TEST_PUBLICATION_REACHED.store(false, Ordering::Release);
    TEST_PUBLICATION_OBSERVED.store(false, Ordering::Release);
    TEST_PUBLICATION_RESUME.store(true, Ordering::Release);
}

pub(crate) fn test_arm_publication_pause(cpu: usize) {
    test_reset_publication_pause();
    TEST_PUBLICATION_CPU.store(cpu as u64, Ordering::Release);
    TEST_PUBLICATION_RESUME.store(false, Ordering::Release);
    TEST_PUBLICATION_ARMED.store(true, Ordering::Release);
}

pub(crate) fn test_disarm_publication_pause() {
    TEST_PUBLICATION_ARMED.store(false, Ordering::Release);
    TEST_PUBLICATION_RESUME.store(true, Ordering::Release);
}

pub(crate) fn test_publication_pause_reached() -> bool {
    TEST_PUBLICATION_REACHED.load(Ordering::Acquire)
}

pub(crate) fn test_publication_delivery_observed() -> bool {
    TEST_PUBLICATION_OBSERVED.load(Ordering::Acquire)
}

fn test_publication_pause_point(cpu: usize, sequence: u64) {
    if !frame::retirement_trace_enabled()
        || !TEST_PUBLICATION_ARMED.load(Ordering::Acquire)
        || TEST_PUBLICATION_CPU.load(Ordering::Acquire) != cpu as u64
    {
        return;
    }
    if TEST_PUBLICATION_ARMED.swap(false, Ordering::AcqRel) {
        TEST_PUBLICATION_SEQUENCE.store(sequence, Ordering::Release);
        TEST_PUBLICATION_REACHED.store(true, Ordering::Release);
        while !TEST_PUBLICATION_RESUME.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
    }
}

/// Publish one request to interrupt handlers. The target snapshot must be recorded before this
/// boundary. Keeping the store and test gate together makes the pending-delivery regression pause
/// between publication and any subsequent snapshot in the rejected ordering.
fn publish_pending(cpu: usize, sequence: u64) {
    PENDING[cpu].store(sequence, Ordering::SeqCst);
    test_cross_request_publication_point(cpu, sequence);
    test_publication_pause_point(cpu, sequence);
}

fn test_publication_delivery_point(cpu: usize, sequence: u64) {
    if TEST_PUBLICATION_REACHED.load(Ordering::Acquire)
        && TEST_PUBLICATION_CPU.load(Ordering::Acquire) == cpu as u64
        && TEST_PUBLICATION_SEQUENCE.load(Ordering::Acquire) == sequence
    {
        TEST_PUBLICATION_OBSERVED.store(true, Ordering::Release);
        TEST_PUBLICATION_RESUME.store(true, Ordering::Release);
    }
}

static TEST_NESTED_ARMED: AtomicBool = AtomicBool::new(false);
static TEST_NESTED_CPU: AtomicU64 = AtomicU64::new(0);
static TEST_NESTED_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TEST_NESTED_OUTER_REACHED: AtomicBool = AtomicBool::new(false);
static TEST_NESTED_INNER_DONE: AtomicBool = AtomicBool::new(false);
static TEST_NESTED_OUTER_DONE: AtomicBool = AtomicBool::new(false);

pub(crate) fn test_reset_nested_delivery() {
    TEST_NESTED_ARMED.store(false, Ordering::Release);
    TEST_NESTED_CPU.store(0, Ordering::Release);
    TEST_NESTED_SEQUENCE.store(0, Ordering::Release);
    TEST_NESTED_OUTER_REACHED.store(false, Ordering::Release);
    TEST_NESTED_INNER_DONE.store(false, Ordering::Release);
    TEST_NESTED_OUTER_DONE.store(false, Ordering::Release);
}

pub(crate) fn test_arm_nested_delivery(cpu: usize) {
    test_reset_nested_delivery();
    TEST_NESTED_CPU.store(cpu as u64, Ordering::Release);
    TEST_NESTED_ARMED.store(true, Ordering::Release);
}

pub(crate) fn test_disarm_nested_delivery() {
    TEST_NESTED_ARMED.store(false, Ordering::Release);
}

pub(crate) fn test_nested_delivery_armed(cpu: usize) -> bool {
    TEST_NESTED_ARMED.load(Ordering::Acquire)
        && TEST_NESTED_CPU.load(Ordering::Acquire) == cpu as u64
}

pub(crate) fn test_nested_delivery_observed() -> bool {
    TEST_NESTED_OUTER_REACHED.load(Ordering::Acquire)
        && TEST_NESTED_INNER_DONE.load(Ordering::Acquire)
        && TEST_NESTED_OUTER_DONE.load(Ordering::Acquire)
}

fn test_nested_delivery_pause_point(cpu: usize, sequence: u64, nmi: bool) -> bool {
    if nmi || !test_nested_delivery_armed(cpu) || TEST_NESTED_OUTER_REACHED.load(Ordering::Acquire)
    {
        return false;
    }
    TEST_NESTED_SEQUENCE.store(sequence, Ordering::Release);
    if TEST_NESTED_OUTER_REACHED.swap(true, Ordering::AcqRel) {
        return false;
    }
    while !TEST_NESTED_INNER_DONE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    true
}

fn test_nested_delivery_exit(cpu: usize, sequence: u64, nmi: bool, outer_paused: bool) {
    if !test_nested_delivery_armed(cpu) || TEST_NESTED_SEQUENCE.load(Ordering::Acquire) != sequence
    {
        return;
    }
    if outer_paused {
        TEST_NESTED_OUTER_DONE.store(true, Ordering::Release);
    } else if nmi && TEST_NESTED_OUTER_REACHED.load(Ordering::Acquire) {
        TEST_NESTED_INNER_DONE.store(true, Ordering::Release);
    }
}

static TEST_CROSS_ARMED: AtomicBool = AtomicBool::new(false);
static TEST_CROSS_CPU: AtomicU64 = AtomicU64::new(0);
static TEST_CROSS_A_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TEST_CROSS_B_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TEST_CROSS_OUTER_REACHED: AtomicBool = AtomicBool::new(false);
static TEST_CROSS_INNER_DONE: AtomicBool = AtomicBool::new(false);
static TEST_CROSS_OUTER_DONE: AtomicBool = AtomicBool::new(false);
static TEST_CROSS_B_PUBLISHED: AtomicBool = AtomicBool::new(false);
static TEST_CROSS_B_DONE: AtomicBool = AtomicBool::new(false);

pub(crate) fn test_reset_cross_request_delivery() {
    TEST_CROSS_ARMED.store(false, Ordering::Release);
    TEST_CROSS_CPU.store(0, Ordering::Release);
    TEST_CROSS_A_SEQUENCE.store(0, Ordering::Release);
    TEST_CROSS_B_SEQUENCE.store(0, Ordering::Release);
    TEST_CROSS_OUTER_REACHED.store(false, Ordering::Release);
    TEST_CROSS_INNER_DONE.store(false, Ordering::Release);
    TEST_CROSS_OUTER_DONE.store(false, Ordering::Release);
    TEST_CROSS_B_PUBLISHED.store(false, Ordering::Release);
    TEST_CROSS_B_DONE.store(false, Ordering::Release);
}

pub(crate) fn test_arm_cross_request_delivery(cpu: usize) {
    test_reset_cross_request_delivery();
    TEST_CROSS_CPU.store(cpu as u64, Ordering::Release);
    TEST_CROSS_ARMED.store(true, Ordering::Release);
}

pub(crate) fn test_disarm_cross_request_delivery() {
    TEST_CROSS_ARMED.store(false, Ordering::Release);
}

pub(crate) fn test_cross_request_delivery_armed(cpu: usize) -> bool {
    TEST_CROSS_ARMED.load(Ordering::Acquire) && TEST_CROSS_CPU.load(Ordering::Acquire) == cpu as u64
}

pub(crate) fn test_cross_request_delivery_observed() -> bool {
    TEST_CROSS_OUTER_REACHED.load(Ordering::Acquire)
        && TEST_CROSS_INNER_DONE.load(Ordering::Acquire)
        && TEST_CROSS_OUTER_DONE.load(Ordering::Acquire)
        && TEST_CROSS_B_PUBLISHED.load(Ordering::Acquire)
        && TEST_CROSS_B_DONE.load(Ordering::Acquire)
}

fn test_cross_request_pause_point(cpu: usize, sequence: u64, nmi: bool) -> bool {
    if nmi
        || !test_cross_request_delivery_armed(cpu)
        || TEST_CROSS_OUTER_REACHED.load(Ordering::Acquire)
    {
        return false;
    }
    TEST_CROSS_A_SEQUENCE.store(sequence, Ordering::Release);
    if TEST_CROSS_OUTER_REACHED.swap(true, Ordering::AcqRel) {
        return false;
    }
    while !TEST_CROSS_B_PUBLISHED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    true
}

fn test_cross_request_publication_point(cpu: usize, sequence: u64) {
    if !test_cross_request_delivery_armed(cpu)
        || !TEST_CROSS_OUTER_REACHED.load(Ordering::Acquire)
        || TEST_CROSS_A_SEQUENCE.load(Ordering::Acquire) == sequence
    {
        return;
    }
    TEST_CROSS_B_SEQUENCE.store(sequence, Ordering::Release);
    TEST_CROSS_B_PUBLISHED.store(true, Ordering::Release);
}

fn test_cross_request_delivery_gate(cpu: usize, sequence: u64) {
    if test_cross_request_delivery_armed(cpu)
        && TEST_CROSS_B_PUBLISHED.load(Ordering::Acquire)
        && TEST_CROSS_B_SEQUENCE.load(Ordering::Acquire) == sequence
    {
        while !TEST_CROSS_OUTER_DONE.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
    }
}

fn test_cross_request_delivery_exit(cpu: usize, sequence: u64, nmi: bool, outer_paused: bool) {
    if !test_cross_request_delivery_armed(cpu) {
        return;
    }
    if outer_paused {
        TEST_CROSS_OUTER_DONE.store(true, Ordering::Release);
        return;
    }
    if nmi
        && TEST_CROSS_OUTER_REACHED.load(Ordering::Acquire)
        && TEST_CROSS_A_SEQUENCE.load(Ordering::Acquire) == sequence
    {
        TEST_CROSS_INNER_DONE.store(true, Ordering::Release);
    }
    if TEST_CROSS_B_PUBLISHED.load(Ordering::Acquire)
        && TEST_CROSS_B_SEQUENCE.load(Ordering::Acquire) == sequence
    {
        TEST_CROSS_B_DONE.store(true, Ordering::Release);
    }
}

/// The pending sequence for `cpu`, or zero when no request is published.
pub fn pending_sequence(cpu: usize) -> u64 {
    PENDING
        .get(cpu)
        .map(|slot| slot.load(Ordering::SeqCst))
        .unwrap_or(0)
}

/// Whether `cpu` has completed the requested sequence. Record the shooter's observation before
/// any caller can act on it; the target records its invalidation before publishing either word.
fn acked(cpu: usize, sequence: u64, trace_context: frame::RetirementTraceContext) -> bool {
    let observed = ACKED[cpu].load(Ordering::SeqCst) == sequence
        || LAST[cpu].load(Ordering::SeqCst) == sequence;
    if observed {
        frame::record_retirement_target_event(
            trace_context,
            frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
            frame::RetirementEventKind::Acknowledgement,
            sequence,
            cpu as u64,
        );
    }
    observed
}

/// Invalidate `addr..addr + len` on every online CPU, without a known root.
///
/// Used for a kernel mapping change or a caller that does not own the address space; every
/// online CPU is a candidate because the range cannot be attributed to one root.
pub fn flush_range(addr: u64, len: u64) -> bool {
    flush_range_for_root(0, addr, len)
}

/// Invalidate `addr..addr + len` in the address space rooted at `root`.
///
/// The local CPU is flushed unconditionally; a remote CPU receives one IPI only when its
/// published CR3 names `root`, and acknowledges after executing the invalidation. A target that
/// still has not acknowledged at the hold bound makes the call return `false`; the caller then
/// keeps the frames instead of reusing them.
pub fn flush_range_for_root(root: u64, addr: u64, len: u64) -> bool {
    debug_assert!(
        !percpu::unmap_lock_held(),
        "TLB shootdown while holding the address-space lock"
    );
    if len == 0 {
        return true;
    }
    // Order the page-table stores (Intel SDM Vol. 3A 4.10.4: invalidations must follow the
    // paging-structure updates) before the local invalidation and remote request publication.
    fence(Ordering::SeqCst);
    let trace_context = frame::current_retirement_trace_context();
    let me = percpu::this_cpu();
    let online = super::online_cpus();
    ap_start::flush_range_local(addr, len);
    frame::record_retirement_event(
        trace_context,
        frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
        frame::RetirementEventKind::Invalidation,
        addr,
    );
    if vf13_tlb_failure(addr, len) {
        return false;
    }
    if online <= 1 {
        return true;
    }

    let _guard = ActiveGuard::acquire();
    let inject = INJECT_FAILURE.swap(0, Ordering::AcqRel) != 0;
    let ack_order = INJECT_ACK_ORDER.swap(false, Ordering::AcqRel);
    let start = time::now_ns();
    let wait = TlbWait::new(start, STALL_REPORT_NS, ACK_HOLD_NS);
    let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    ADDRESS.store(addr, Ordering::SeqCst);
    LENGTH.store(len, Ordering::SeqCst);

    let known_root = root != 0;
    // Snapshot the target set under the root lifetime interlock. A CPU switching into the
    // changed root is included through its incoming transition/handoff state; if the switch
    // starts after this snapshot, the same interlock orders its hardware installation after the
    // page-table stores published above.
    let target_mask = if known_root {
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.root_target_mask(root)
    } else {
        u64::MAX
    };
    let mut targeted = [false; MAX_CPUS];
    let mut cpu = 0usize;
    while cpu < online {
        let bit = 1u64
            .checked_shl(u32::try_from(cpu).unwrap_or(u32::MAX))
            .unwrap_or(0);
        let cpu_root = if known_root && target_mask & bit != 0 {
            root
        } else {
            0
        };
        let target = targets_cpu(known_root, root, cpu_root, cpu == me);
        if let Some(slot) = targeted.get_mut(cpu) {
            *slot = target;
        }
        if target {
            RETIREMENT_MAILBOXES[cpu].store(trace_context, sequence);
            ACKED[cpu].store(0, Ordering::SeqCst);
            // A pending older delivery may read this request as soon as PENDING changes. Record
            // its selected target and sequence first so that delivery cannot precede the snapshot.
            frame::record_retirement_target_event(
                trace_context,
                frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
                frame::RetirementEventKind::TargetSnapshot,
                sequence,
                cpu as u64,
            );
            publish_pending(cpu, sequence);
        }
        cpu = cpu.saturating_add(1);
    }
    let mut skipped = false;
    let mut ack_order_armed = false;
    let mut targeted_count = 0u64;
    let mut fixed_ipis = 0u64;
    let mut nmis = 0u64;
    let mut nmi_sent = [false; MAX_CPUS];
    cpu = 0;
    while cpu < online {
        if targeted.get(cpu).copied().unwrap_or(false) {
            targeted_count = targeted_count.saturating_add(1);
            if inject && !skipped {
                skipped = true;
                // Fault injection only: this target gets no delivery and no fallback, so the
                // historical lost-ack timeout path stays deterministic.
                if let Some(slot) = nmi_sent.get_mut(cpu) {
                    *slot = true;
                }
            } else {
                if ack_order && !ack_order_armed {
                    // One target acks well inside the deadline; the shooter is stalled below.
                    arm_ack_delay(cpu, ACK_ORDER_DELAY_NS);
                    ack_order_armed = true;
                }
                // The fixed IPI stays pending in the target's local APIC while NMI is blocked
                // or the target is not running. It is the primary delivery; the NMI is sent
                // immediately only when the published context cannot take a maskable IPI.
                test_cross_request_delivery_gate(cpu, sequence);
                ipi::send_tlb_ipi(cpu);
                fixed_ipis = fixed_ipis.saturating_add(1);
                if !takes_fixed_ipi(cpu) {
                    send_nmi(cpu);
                    nmis = nmis.saturating_add(1);
                    if let Some(slot) = nmi_sent.get_mut(cpu) {
                        *slot = true;
                    }
                }
            }
        }
        cpu = cpu.saturating_add(1);
    }
    TARGETS.fetch_add(targeted_count, Ordering::SeqCst);

    // The caller may be inside a syscall or page fault with IF clear. Re-enable interrupts only
    // while waiting so a target that is spinning on the address-space lock can still take the
    // IPI. `ActiveGuard::drop` restores the caller's original IF.
    ap_start::enable_local_interrupts();
    let mut all_acked = true;
    let mut warned = false;
    let mut ack_order_stalled = false;
    cpu = 0;
    while cpu < online {
        if targeted.get(cpu).copied().unwrap_or(false) {
            loop {
                if acked(cpu, sequence, trace_context) {
                    break;
                }
                if ack_order && !ack_order_stalled {
                    // Fault injection only: reproduce a host descheduling between the
                    // acknowledgement test above and the deadline check below. The bounded
                    // stall is past the deadline; the target's delayed ack lands during it.
                    ack_order_stalled = true;
                    kprintln!("smp: tlb shootdown ack-order stall cpu={cpu} seq={sequence}");
                    let until = start
                        .saturating_add(STALL_REPORT_NS)
                        .saturating_add(ACK_ORDER_STALL_NS);
                    while time::now_ns() < until {
                        core::hint::spin_loop();
                    }
                }
                let now = time::now_ns();
                if !nmi_sent.get(cpu).copied().unwrap_or(true)
                    && now.saturating_sub(start) >= NMI_FALLBACK_NS
                {
                    // The target was in user context at publish time but has not taken the
                    // maskable IPI inside the grace; pay the non-maskable fallback now.
                    send_nmi(cpu);
                    nmis = nmis.saturating_add(1);
                    if let Some(slot) = nmi_sent.get_mut(cpu) {
                        *slot = true;
                    }
                }
                if wait.past_diagnostic(now) {
                    // The target may have acknowledged between the loop condition and this
                    // clock read; re-read before reporting a delay or a timeout.
                    if acked(cpu, sequence, trace_context) {
                        break;
                    }
                    if inject {
                        // Fault injection only: reproduce the historical lost-ack failure.
                        // The mailbox is cleared so a late IPI is ignored; production never
                        // reaches this path.
                        report_stall("timeout", cpu, sequence, start);
                        PENDING[cpu].store(0, Ordering::SeqCst);
                        all_acked = false;
                        break;
                    }
                    if !warned {
                        // Still waiting: keep the request published and do not proceed without
                        // the acknowledgement.
                        report_stall("ack delay", cpu, sequence, start);
                        warned = true;
                    }
                }
                if wait.released(now) {
                    if acked(cpu, sequence, trace_context) {
                        break;
                    }
                    // Terminal failure: the target never acknowledged inside the hold bound.
                    // The pending sequence stays published so a late delivery still invalidates
                    // its TLB; the caller must not reuse the frames.
                    report_stall("release", cpu, sequence, start);
                    all_acked = false;
                    break;
                }
                core::hint::spin_loop();
            }
        }
        if !all_acked {
            break;
        }
        cpu = cpu.saturating_add(1);
    }
    ap_start::disable_local_interrupts();
    if all_acked {
        // Acquire the completed acknowledgements and execution barriers before the caller can
        // return detached page-table or data frames to the physical allocator.
        fence(Ordering::SeqCst);
    }
    if COST_REPORT.load(Ordering::Acquire) {
        report_cost(
            known_root,
            len,
            targeted_count,
            fixed_ipis,
            nmis,
            all_acked,
            time::now_ns().saturating_sub(start),
        );
    }
    all_acked
}

/// Whether this flush must fail for the VF-13 fixture.
///
/// Test-only: the guest boot flag and the fixture's dedicated VA must both match, and only the
/// first such flush fails. The caller honors the result and fail-stops the faulting process, so
/// the installed frame is never reported as safely translated or released for reuse.
fn vf13_tlb_failure(addr: u64, len: u64) -> bool {
    if addr > VF13_TLB_VA || VF13_TLB_VA >= addr.saturating_add(len) {
        return false;
    }
    if !crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s17-vf13-token")
    {
        return false;
    }
    if VF13_TLB_FAILED.swap(true, Ordering::AcqRel) {
        return false;
    }
    kprintln!("vf13: tlb flush failed");
    true
}

/// Send the non-maskable TLB fallback to `cpu` unless the one-shot self-test hook drops it.
fn send_nmi(cpu: usize) {
    if !DROP_NMI[cpu].swap(false, Ordering::AcqRel) {
        ipi::send_tlb(cpu);
    }
}

/// Whether `cpu` is a user thread that can take the maskable TLB IPI without an immediate NMI.
///
/// The published state and syscall/page-fault flags are the same per-CPU snapshot the stall
/// diagnostic reads. A stale snapshot only costs an early NMI (safe) or the bounded fallback
/// above; it never skips the completion wait.
fn takes_fixed_ipi(cpu: usize) -> bool {
    if test_nested_delivery_armed(cpu) || test_cross_request_delivery_armed(cpu) {
        // Deterministic delivery regressions: send the fixed IPI first and let the normal fallback
        // timer inject the NMI while that fixed handler is paused.
        return true;
    }
    let (state, _, _) = percpu::snapshot(cpu);
    state == 1 && percpu::syscall_state(cpu).0 == 0 && percpu::page_fault_active(cpu) == 0
}

/// Emit one guest receipt for the `s957-tlb-cost` measurement row.
fn report_cost(
    known_root: bool,
    len: u64,
    peers: u64,
    ipis: u64,
    nmis: u64,
    completed: bool,
    waited_ns: u64,
) {
    kprintln!(
        "s957-tlb-cost: root={} pages={} peers={} ipi={} nmi={} completion={} wait_ns={}",
        if known_root { "known" } else { "all" },
        len.div_ceil(4096),
        peers,
        ipis,
        nmis,
        if completed { "ok" } else { "failed" },
        waited_ns
    );
}

/// Print the bounded diagnostic for a target that has not acknowledged within 100 ms.
fn report_stall(kind: &str, cpu: usize, sequence: u64, start: u64) {
    let (state, last_irq, last_state) = percpu::snapshot(cpu);
    let (in_syscall, user_flags, syscall_number) = percpu::syscall_state(cpu);
    let page_fault = percpu::page_fault_active(cpu);
    let page_fault_phase = percpu::page_fault_phase(cpu);
    let wait_phase = percpu::wait_phase(cpu);
    let now = time::now_ns();
    let ack_time = LAST_TIME[cpu].load(Ordering::SeqCst);
    kprintln!(
        "smp: tlb shootdown {kind} on cpu {cpu} seq={sequence} last={} flushes={} targets={} state={state} syscall={in_syscall} pf={page_fault} pfp={page_fault_phase} wq={wait_phase} nr={syscall_number:#x} user_if={} irq_age_ms={} state_age_ms={} ack_after_ms={} ack_age_ms={}",
        LAST[cpu].load(Ordering::SeqCst),
        flush_count(cpu),
        target_count(),
        (user_flags >> 9) & 1,
        now.saturating_sub(last_irq) / 1_000_000,
        now.saturating_sub(last_state) / 1_000_000,
        if ack_time >= start {
            ack_time.saturating_sub(start) / 1_000_000
        } else {
            u64::MAX
        },
        now.saturating_sub(ack_time) / 1_000_000
    );
}

/// Handle a fixed TLB IPI on the current CPU.
pub fn handle_ipi() -> bool {
    handle_ipi_delivery(false)
}

/// Handle the NMI form of a TLB shootdown on the current CPU.
pub fn handle_nmi() -> bool {
    handle_ipi_delivery(true)
}

/// Returns true when a pending shootdown was found and acknowledged. The NMI entry uses the
/// result to distinguish a shootdown from an unexpected non-maskable interrupt.
fn handle_ipi_delivery(nmi: bool) -> bool {
    let cpu = percpu::this_cpu();
    let delay = ACK_DELAY_NS[cpu].swap(0, Ordering::AcqRel);
    if delay != 0 {
        time::delay_ns(delay);
    }
    let sequence = PENDING[cpu].load(Ordering::SeqCst);
    if sequence == 0 || LAST[cpu].load(Ordering::SeqCst) == sequence {
        return false;
    }
    let addr = ADDRESS.load(Ordering::SeqCst);
    let len = LENGTH.load(Ordering::SeqCst);
    let cross_outer_paused = test_cross_request_pause_point(cpu, sequence, nmi);
    let trace_context = RETIREMENT_MAILBOXES[cpu].load(sequence);
    ap_start::flush_range_local(addr, len);
    // Complete and count the captured hardware flush even when its trace identity became stale.
    fence(Ordering::SeqCst);
    FLUSHES[cpu].fetch_add(1, Ordering::SeqCst);
    let Some(trace_context) = trace_context else {
        // Replacement is published only after another handler completed this request. Do not
        // attribute or acknowledge the stale capture under the replacement's operation.
        test_cross_request_delivery_exit(cpu, sequence, nmi, cross_outer_paused);
        test_publication_delivery_point(cpu, sequence);
        return false;
    };
    if LAST[cpu].load(Ordering::SeqCst) == sequence {
        // A nested handler completed the request while this handler was capturing its context.
        test_cross_request_delivery_exit(cpu, sequence, nmi, cross_outer_paused);
        test_publication_delivery_point(cpu, sequence);
        return false;
    }
    frame::record_retirement_target_event(
        trace_context,
        frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
        frame::RetirementEventKind::Invalidation,
        sequence,
        cpu as u64,
    );
    let outer_paused = test_nested_delivery_pause_point(cpu, sequence, nmi);
    // The invalidation record above precedes both completion words. The shooter records its
    // correlated acknowledgement in `acked` before it can return success and release frames.
    LAST[cpu].store(sequence, Ordering::SeqCst);
    frame::test_ack_signal_pause_point();
    LAST_TIME[cpu].store(time::now_ns(), Ordering::SeqCst);
    ACKED[cpu].store(sequence, Ordering::SeqCst);
    test_nested_delivery_exit(cpu, sequence, nmi, outer_paused);
    test_cross_request_delivery_exit(cpu, sequence, nmi, cross_outer_paused);
    test_publication_delivery_point(cpu, sequence);
    true
}

/// Number of TLB IPIs handled by `cpu` (self-test diagnostics).
pub fn flush_count(cpu: usize) -> u64 {
    FLUSHES
        .get(cpu)
        .map(|counter| counter.load(Ordering::Relaxed))
        .unwrap_or(0)
}

/// Number of remote CPUs targeted by every shootdown (delivery accounting).
pub fn target_count() -> u64 {
    TARGETS.load(Ordering::Relaxed)
}
