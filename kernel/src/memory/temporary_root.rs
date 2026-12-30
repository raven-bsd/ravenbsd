// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Temporary user-root activation through the shared root lifetime protocol.
//!
//! A temporary installation borrows both the target root and the caller's saved root before the
//! architecture switch starts. The target switch and restoration use the same lifecycle
//! admission/publication path as scheduler switches, so target snapshots and retirement observe
//! every boundary. The saved root stays borrowed until restoration completes; neither root can be
//! retired or mutated by an external destroyer while the temporary installation depends on it.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::root_lifecycle::{RootBorrow, RootIncarnation, RootLifecycle};

/// Boundary phases exposed to deterministic temporary-activation regression fixtures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum TemporaryRootStage {
    /// Both roots are borrowed and the hardware switch has not started.
    BeforeActivation = 1,
    /// The target root is installed and published for shootdown targeting.
    AfterActivation = 2,
    /// The protected operation finished and restoration has not started.
    BeforeRestore = 3,
    /// The saved root is installed and published; borrows are still live until return.
    AfterRestore = 4,
}

/// Outcome of one temporary root activation.
pub enum TemporaryRootOutcome<R> {
    /// The operation ran and any hardware transition was restored.
    Completed {
        /// Value returned by the protected operation.
        result: R,
        /// True when hardware temporarily switched away from the saved root.
        #[allow(dead_code)]
        transitioned: bool,
    },
    /// Borrowing, saved-binding capture or the target activation failed before the operation.
    Refused,
    /// The target operation ran but restoring the saved root failed; callers must fail closed.
    RestoreFailed,
}

/// Run `function` with `target` temporarily installed under the root lifetime protocol.
///
/// The target borrow must have been issued by `lifecycle`; a foreign registry binding is refused
/// before the same-root shortcut or any switch. The caller supplies activation callbacks that
/// receive the matching borrow witness so already-admitted borrowers can install and restore
/// roots after destruction intent has published a retirement marker. If restoration fails, the
/// protocol attempts `recover` to publish a known safe root before releasing either borrow; when
/// recovery also fails it invokes `fatal` while both borrows remain live for terminal containment.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_temporary_root<'a, R>(
    lifecycle: &'a RootLifecycle,
    cpu: usize,
    target: RootBorrow<'a>,
    asid: u16,
    mut activate: impl FnMut(u64, RootIncarnation, u16, &RootBorrow<'a>) -> bool,
    mut restore: impl FnMut(u64, RootIncarnation, u16, &RootBorrow<'a>) -> bool,
    mut recover: impl FnMut() -> bool,
    pause: impl Fn(TemporaryRootStage, usize),
    fatal: impl FnOnce(),
    function: impl FnOnce() -> R,
) -> TemporaryRootOutcome<R> {
    if !target.issued_by(lifecycle) {
        return TemporaryRootOutcome::Refused;
    }
    let Some((saved_root, saved_incarnation)) = lifecycle.current_binding(cpu) else {
        return TemporaryRootOutcome::Refused;
    };
    if target.root() == saved_root && target.incarnation() == saved_incarnation {
        let result = function();
        return TemporaryRootOutcome::Completed {
            result,
            transitioned: false,
        };
    }
    let Some(saved) = lifecycle.borrow_root(saved_root, saved_incarnation) else {
        return TemporaryRootOutcome::Refused;
    };
    pause(TemporaryRootStage::BeforeActivation, cpu);
    if !activate(target.root(), target.incarnation(), asid, &target) {
        return TemporaryRootOutcome::Refused;
    }
    pause(TemporaryRootStage::AfterActivation, cpu);
    let result = function();
    pause(TemporaryRootStage::BeforeRestore, cpu);
    if !restore(saved_root, saved_incarnation, 0, &saved) {
        if recover() {
            drop(saved);
            drop(target);
            return TemporaryRootOutcome::RestoreFailed;
        }
        fatal();
        loop {
            core::hint::spin_loop();
        }
    }
    pause(TemporaryRootStage::AfterRestore, cpu);
    drop(saved);
    drop(target);
    TemporaryRootOutcome::Completed {
        result,
        transitioned: true,
    }
}

static PAUSE_STAGE: AtomicU64 = AtomicU64::new(0);
static PAUSE_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
static PAUSE_REACHED: AtomicBool = AtomicBool::new(false);
static PAUSE_RELEASE: AtomicBool = AtomicBool::new(false);
static PAUSE_HARDWARE_ROOT: AtomicU64 = AtomicU64::new(0);

/// Arm one deterministic temporary-activation boundary pause on `cpu`.
#[allow(dead_code)]
pub(crate) fn arm_temporary_root_pause(cpu: usize, stage: TemporaryRootStage) {
    PAUSE_REACHED.store(false, Ordering::SeqCst);
    PAUSE_RELEASE.store(false, Ordering::SeqCst);
    PAUSE_HARDWARE_ROOT.store(0, Ordering::SeqCst);
    PAUSE_CPU.store(u64::try_from(cpu).unwrap_or(u64::MAX), Ordering::SeqCst);
    PAUSE_STAGE.store(stage as u64, Ordering::SeqCst);
}

/// True when the armed temporary boundary was reached.
#[allow(dead_code)]
pub(crate) fn temporary_root_pause_reached() -> bool {
    PAUSE_REACHED.load(Ordering::Acquire)
}

/// Hardware root installed on the paused CPU at the reached temporary boundary.
#[allow(dead_code)]
pub(crate) fn temporary_root_pause_hardware_root() -> u64 {
    PAUSE_HARDWARE_ROOT.load(Ordering::Acquire)
}

/// Release a temporary activation suspended at its armed boundary.
#[allow(dead_code)]
pub(crate) fn release_temporary_root_pause() {
    PAUSE_RELEASE.store(true, Ordering::SeqCst);
}

/// Disarm every temporary activation boundary pause.
#[allow(dead_code)]
pub(crate) fn disarm_temporary_root_pause() {
    PAUSE_STAGE.store(0, Ordering::SeqCst);
    PAUSE_CPU.store(u64::MAX, Ordering::SeqCst);
    PAUSE_RELEASE.store(true, Ordering::SeqCst);
    PAUSE_REACHED.store(false, Ordering::SeqCst);
}

/// Boundary hook called by the production temporary activation path.
///
/// When armed by a selftest fixture, the CPU waits for release while the temporary root remains
/// installed. The scheduler critical section still has preemption disabled; on AArch64 the pause
/// opens IRQ delivery so a targeted TLB shootdown SGI can complete against the installed root.
#[allow(dead_code)]
pub(crate) fn temporary_root_pause(stage: TemporaryRootStage, cpu: usize) {
    if PAUSE_STAGE.load(Ordering::Relaxed) != stage as u64 {
        return;
    }
    if PAUSE_CPU.load(Ordering::Relaxed) != u64::try_from(cpu).unwrap_or(u64::MAX) {
        return;
    }
    #[cfg(not(test))]
    PAUSE_HARDWARE_ROOT.store(crate::sched::context::read_cr3(), Ordering::Release);
    PAUSE_REACHED.store(true, Ordering::Release);
    #[cfg(target_arch = "aarch64")]
    let saved_daif: u64;
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the pause is reached under the scheduler critical section; temporarily enabling
    // IRQ delivery lets a targeted shootdown handler acknowledge while preemption stays disabled.
    // The saved DAIF is restored before returning into the critical section.
    unsafe {
        core::arch::asm!(
            "mrs {}, daif",
            "msr daifclr, #2",
            out(reg) saved_daif,
            options(nomem, nostack, preserves_flags),
        );
    }
    while !PAUSE_RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: restore the exact DAIF captured above on the same CPU.
    unsafe {
        core::arch::asm!(
            "msr daif, {}",
            in(reg) saved_daif,
            options(nomem, nostack, preserves_flags),
        );
    }
}

#[cfg(test)]
#[path = "temporary_root_ut.rs"]
mod tests;
