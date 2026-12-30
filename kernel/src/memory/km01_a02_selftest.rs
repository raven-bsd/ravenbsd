// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `selftest=km01-a02`: actual architectural switch/destruction races for root lifetime.
//!
//! The monitor on CPU 0 pauses a real context switch on CPU 1 at terminal handoff, transition
//! publication, before final architectural synchronization, and after hardware installation but
//! before current publication. A persistent destroyer on CPU 2 attempts real address-space
//! destruction concurrently. The fixture proves that retirement blocks on the in-progress switch,
//! keeps the physical root tree out of the allocator, and resolves to release after departure or
//! fail-stop quarantine while the CPU remains active. x86-64 additionally invokes a targeted
//! shootdown while the incoming root is installed but not yet published, proving the switch CPU
//! is included in the consistent target snapshot.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::boot;
use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::frame;
use crate::memory::root_lifecycle::{
    ActivationError, ROOT_LIFECYCLE, RootIncarnation, SwitchStage, arm_departure_wait_probe,
    arm_switch_pause, departure_wait_seen, disarm_departure_wait_probe, disarm_switch_pause,
    release_switch_pause, switch_pause_reached,
};
use crate::memory::uspace::{self, UserAddressSpace};
use crate::sched;
use crate::sched::sleep;
use crate::sched::thread::{Thread, ThreadState};
use crate::time;

const PAGE: u64 = 4096;
const WAIT_NS: u64 = 5_000_000_000;
const PROBE_VA: u64 = 0x0000_0000_6000_0000;
const MAX_RECYCLE_PROBES: usize = 512;

static DESTROY_SPACE: spin::Mutex<Option<UserAddressSpace>> = spin::Mutex::new(None);
static DESTROY_READY: AtomicBool = AtomicBool::new(false);
static DESTROY_GO: AtomicU64 = AtomicU64::new(0);
static DESTROY_DONE: AtomicU64 = AtomicU64::new(0);

static TARGET_READY: AtomicBool = AtomicBool::new(false);
static TARGET_STOP: AtomicBool = AtomicBool::new(false);

fn fail(step: u32) -> ! {
    kprintln!("km01-a02: failed step={step}");
    boot::exit_qemu(0x11);
}

fn wait_until(step: u32, mut condition: impl FnMut() -> bool) {
    let start = time::now_ns();
    while !condition() {
        if time::now_ns().saturating_sub(start) > WAIT_NS {
            fail(step);
        }
        sleep::sleep_ns(1_000_000);
    }
}

fn empty_space(step: u32) -> UserAddressSpace {
    let aspace = match AddressSpace::new() {
        Ok(space) => space,
        Err(_) => fail(step),
    };
    UserAddressSpace::new(aspace)
}

fn target_entry() {
    TARGET_READY.store(true, Ordering::Release);
    while !TARGET_STOP.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    sched::exit_thread(0);
}

fn spawn_target(root: u64, incarnation: RootIncarnation, step: u32) -> Arc<Thread> {
    TARGET_READY.store(false, Ordering::Release);
    TARGET_STOP.store(false, Ordering::Release);
    match super::selftest_roots::spawn_on_root(
        1,
        "km01-a02-target",
        target_entry,
        root,
        incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step),
    }
}

fn stop_target(thread: &Arc<Thread>, step: u32) {
    TARGET_STOP.store(true, Ordering::Release);
    let Some(kernel_root) = sched::kernel_cr3() else {
        fail(step);
    };
    let Some(kernel_incarnation) = sched::kernel_root_incarnation() else {
        fail(step);
    };
    wait_until(step, || {
        thread.state() == ThreadState::Dead
            // The slot handoff publishes the replacement before context::switch; combining it
            // with the empty handoff state proves the exit switch itself finished even when the
            // incoming fallback root is numerically the same kernel root.
            && sched::holder_state(thread.id)[0] == 0
            && ROOT_LIFECYCLE.current_root(1) == kernel_root
            && ROOT_LIFECYCLE.current_incarnation(1) == kernel_incarnation
            && !ROOT_LIFECYCLE.switch_in_progress_references(kernel_incarnation)
    });
}

fn destroyer_entry() {
    DESTROY_READY.store(true, Ordering::Release);
    let mut seen = 0u64;
    loop {
        let next = DESTROY_GO.load(Ordering::Acquire);
        if next == seen {
            core::hint::spin_loop();
            continue;
        }
        seen = next;
        let space = DESTROY_SPACE.lock().take();
        drop(space);
        DESTROY_DONE.store(seen, Ordering::Release);
    }
}

fn queue_destruction(space: UserAddressSpace, step: u32) -> u64 {
    {
        let mut slot = DESTROY_SPACE.lock();
        if slot.is_some() {
            fail(step);
        }
        *slot = Some(space);
    }
    let sequence = DESTROY_GO.fetch_add(1, Ordering::AcqRel).saturating_add(1);
    DESTROY_GO.store(sequence, Ordering::Release);
    sequence
}

fn wait_destruction(sequence: u64, step: u32) {
    wait_until(step, || DESTROY_DONE.load(Ordering::Acquire) == sequence);
}

fn stage_name(stage: SwitchStage) -> &'static str {
    match stage {
        SwitchStage::AfterTerminalHandoff => "terminal-handoff",
        SwitchStage::TransitionPublished => "transition-published",
        SwitchStage::BeforeFinalSync => "before-final-sync",
        SwitchStage::AfterFinalSync => "after-final-sync",
    }
}

fn cpu1_bit() -> u64 {
    1u64.checked_shl(1).unwrap_or(0)
}

fn run_incoming_destruction(stage: SwitchStage, shootdown: bool, step_base: u32) {
    let space = empty_space(step_base);
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let quarantine_before = uspace::quarantined_roots();

    arm_switch_pause(1, stage);
    let target = spawn_target(root, incarnation, step_base.saturating_add(1));
    wait_until(step_base.saturating_add(2), switch_pause_reached);

    // Current publication must still name the outgoing root at every stage, including after the
    // hardware write but before complete_activation. The incoming root is nevertheless visible to
    // shootdown targeting through the transition/handoff state.
    if ROOT_LIFECYCLE.current_root(1) == root
        || ROOT_LIFECYCLE.root_target_mask(root) & cpu1_bit() == 0
    {
        fail(step_base.saturating_add(3));
    }

    if shootdown {
        #[cfg(target_arch = "x86_64")]
        {
            let before = crate::sched::smp::shootdown::flush_count(1);
            if !crate::sched::smp::shootdown::flush_range_for_root(root, PROBE_VA, PAGE) {
                fail(step_base.saturating_add(4));
            }
            let after = crate::sched::smp::shootdown::flush_count(1);
            if after <= before {
                fail(step_base.saturating_add(5));
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = (PROBE_VA, PAGE);
        }
    }

    let frozen = frame::stats().free_bytes;
    arm_departure_wait_probe(incarnation);
    let sequence = queue_destruction(space, step_base.saturating_add(6));
    wait_until(step_base.saturating_add(7), departure_wait_seen);
    if DESTROY_DONE.load(Ordering::Acquire) == sequence || frame::stats().free_bytes != frozen {
        fail(step_base.saturating_add(8));
    }

    release_switch_pause();
    disarm_switch_pause();
    disarm_departure_wait_probe();
    wait_destruction(sequence, step_base.saturating_add(9));
    wait_until(step_base.saturating_add(10), || {
        TARGET_READY.load(Ordering::Acquire)
    });
    let q = uspace::quarantined_roots().saturating_sub(quarantine_before);
    let fb = frame::stats().free_bytes;
    let lease_present = ROOT_LIFECYCLE.lease_root(root, incarnation).is_some();
    let retiring = ROOT_LIFECYCLE.is_retiring(incarnation);
    // Before activation admission (paused after terminal handoff), retirement wins the
    // interlock: the subsequent activation is refused and the root is released after the
    // switch falls back. Once activation was admitted (transition published), retirement waits
    // for the switch and quarantines the now-current root.
    let admitted = stage != SwitchStage::AfterTerminalHandoff;
    let disposition_ok = if admitted {
        q == 1 && fb == frozen && !lease_present && retiring
    } else {
        q == 0
            && fb >= frozen.saturating_add(PAGE)
            && !lease_present
            && !retiring
            && ROOT_LIFECYCLE.current_root(1) != root
            && !ROOT_LIFECYCLE.validate_binding(root, incarnation)
            && ROOT_LIFECYCLE.begin_activation(0, root, incarnation).err()
                == Some(ActivationError::Stale)
    };
    if !disposition_ok {
        fail(step_base.saturating_add(11));
    }
    stop_target(&target, step_base.saturating_add(12));
    drop(target);
    kprintln!("km01-a02: incoming-{} ok", stage_name(stage));
}

fn run_outgoing_destruction(stage: SwitchStage, step_base: u32) {
    let space = empty_space(step_base);
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let quarantine_before = uspace::quarantined_roots();

    let target = spawn_target(root, incarnation, step_base.saturating_add(1));
    wait_until(step_base.saturating_add(2), || {
        TARGET_READY.load(Ordering::Acquire)
            && ROOT_LIFECYCLE.current_root(1) == root
            && ROOT_LIFECYCLE.current_incarnation(1) == incarnation
    });

    arm_switch_pause(1, stage);
    TARGET_STOP.store(true, Ordering::Release);
    wait_until(step_base.saturating_add(3), switch_pause_reached);

    let frozen = frame::stats().free_bytes;
    arm_departure_wait_probe(incarnation);
    let sequence = queue_destruction(space, step_base.saturating_add(4));
    wait_until(step_base.saturating_add(5), departure_wait_seen);
    if DESTROY_DONE.load(Ordering::Acquire) == sequence || frame::stats().free_bytes != frozen {
        fail(step_base.saturating_add(6));
    }

    release_switch_pause();
    disarm_switch_pause();
    disarm_departure_wait_probe();
    wait_destruction(sequence, step_base.saturating_add(7));
    wait_until(step_base.saturating_add(8), || {
        target.state() == ThreadState::Dead
    });
    if uspace::quarantined_roots().saturating_sub(quarantine_before) != 0
        || frame::stats().free_bytes < frozen.saturating_add(PAGE)
        || ROOT_LIFECYCLE.validate_binding(root, incarnation)
        || ROOT_LIFECYCLE.lease_root(root, incarnation).is_some()
        || ROOT_LIFECYCLE.begin_activation(0, root, incarnation).err()
            != Some(ActivationError::Stale)
    {
        fail(step_base.saturating_add(9));
    }
    drop(target);
    kprintln!("km01-a02: outgoing-{} ok", stage_name(stage));
}

fn run_lease_quarantine(step_base: u32) {
    let space = empty_space(step_base);
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let lease = match ROOT_LIFECYCLE.lease_root(root, incarnation) {
        Some(lease) => lease,
        None => fail(step_base.saturating_add(1)),
    };
    let frozen = frame::stats().free_bytes;
    let quarantine_before = uspace::quarantined_roots();
    let sequence = queue_destruction(space, step_base.saturating_add(2));
    wait_destruction(sequence, step_base.saturating_add(3));
    if uspace::quarantined_roots().saturating_sub(quarantine_before) != 1
        || frame::stats().free_bytes != frozen
        || !ROOT_LIFECYCLE.is_retiring(incarnation)
        || ROOT_LIFECYCLE.lease_root(root, incarnation).is_some()
        || ROOT_LIFECYCLE.begin_activation(0, root, incarnation).err()
            != Some(ActivationError::Retiring)
    {
        fail(step_base.saturating_add(4));
    }
    drop(lease);
    if frame::stats().free_bytes != frozen
        || ROOT_LIFECYCLE.begin_activation(0, root, incarnation).err()
            != Some(ActivationError::Retiring)
    {
        fail(step_base.saturating_add(5));
    }
    kprintln!("km01-a02: lease-quarantine ok");
}

fn run_refusal(step_base: u32) {
    let space = empty_space(step_base);
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    if ROOT_LIFECYCLE.begin_retirement(root, incarnation).is_err() {
        fail(step_base.saturating_add(1));
    }
    if ROOT_LIFECYCLE.begin_activation(1, root, incarnation).err()
        != Some(ActivationError::Retiring)
        || ROOT_LIFECYCLE.lease_root(root, incarnation).is_some()
    {
        fail(step_base.saturating_add(2));
    }
    let frozen = frame::stats().free_bytes;
    let quarantine_before = uspace::quarantined_roots();
    drop(space);
    if uspace::quarantined_roots().saturating_sub(quarantine_before) != 1
        || frame::stats().free_bytes != frozen
        || !ROOT_LIFECYCLE.is_retiring(incarnation)
        || ROOT_LIFECYCLE.lease_root(root, incarnation).is_some()
    {
        fail(step_base.saturating_add(3));
    }
    kprintln!("km01-a02: refusal ok");
}

fn irq_enabled() -> bool {
    let flags = crate::sync::disable_interrupts();
    crate::sync::restore_interrupts(flags);
    #[cfg(target_arch = "x86_64")]
    {
        flags & (1 << 9) != 0
    }
    #[cfg(target_arch = "aarch64")]
    {
        flags & (1 << 7) == 0
    }
}

fn run_irq_state(step_base: u32) {
    if !irq_enabled() {
        fail(step_base);
    }
    let space = empty_space(step_base.saturating_add(1));
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let lease = match ROOT_LIFECYCLE.lease_root(root, incarnation) {
        Some(lease) => lease,
        None => fail(step_base.saturating_add(2)),
    };
    if !irq_enabled() {
        fail(step_base.saturating_add(3));
    }
    drop(lease);
    if !irq_enabled() {
        fail(step_base.saturating_add(4));
    }

    // An already-masked caller must remain masked across every lifecycle acquisition and drop.
    let flags = crate::sync::disable_interrupts();
    let nested = match ROOT_LIFECYCLE.lease_root(root, incarnation) {
        Some(lease) => lease,
        None => fail(step_base.saturating_add(5)),
    };
    if irq_enabled() {
        fail(step_base.saturating_add(6));
    }
    let _ = ROOT_LIFECYCLE.root_target_mask(root);
    if irq_enabled() {
        fail(step_base.saturating_add(7));
    }
    drop(nested);
    if irq_enabled() {
        fail(step_base.saturating_add(8));
    }
    crate::sync::restore_interrupts(flags);
    if !irq_enabled() {
        fail(step_base.saturating_add(9));
    }
    drop(space);
    kprintln!("km01-a02: irq-state ok");
}

fn run_recycled_root(step_base: u32) {
    let old = empty_space(step_base);
    let old_root = old.root().0;
    let old_incarnation = old.root_incarnation();
    drop(old);
    if ROOT_LIFECYCLE.validate_binding(old_root, old_incarnation)
        || ROOT_LIFECYCLE
            .lease_root(old_root, old_incarnation)
            .is_some()
        || ROOT_LIFECYCLE
            .begin_activation(0, old_root, old_incarnation)
            .err()
            != Some(ActivationError::Stale)
    {
        fail(step_base.saturating_add(1));
    }

    let mut spaces: Vec<UserAddressSpace> = Vec::new();
    let mut reused = None;
    let mut probe = 0usize;
    while probe < MAX_RECYCLE_PROBES {
        let space = empty_space(step_base.saturating_add(2));
        if space.root().0 == old_root {
            reused = Some(space);
            break;
        }
        spaces.push(space);
        probe = probe.saturating_add(1);
    }
    let Some(space) = reused else {
        fail(step_base.saturating_add(3));
    };
    let new_root = space.root().0;
    let new_incarnation = space.root_incarnation();
    if new_root != old_root
        || new_incarnation == old_incarnation
        || ROOT_LIFECYCLE.is_retiring(new_incarnation)
        || !ROOT_LIFECYCLE.validate_binding(new_root, new_incarnation)
        || ROOT_LIFECYCLE
            .lease_root(new_root, old_incarnation)
            .is_some()
        || ROOT_LIFECYCLE
            .begin_activation(0, new_root, old_incarnation)
            .err()
            != Some(ActivationError::Stale)
    {
        fail(step_base.saturating_add(4));
    }
    let lease = match ROOT_LIFECYCLE.lease_root(new_root, new_incarnation) {
        Some(lease) => lease,
        None => fail(step_base.saturating_add(5)),
    };
    drop(lease);
    spaces.push(space);

    // The recycled frame's fresh incarnation is admissible for a real switch.
    let target = spawn_target(new_root, new_incarnation, step_base.saturating_add(6));
    wait_until(step_base.saturating_add(7), || {
        TARGET_READY.load(Ordering::Acquire)
            && ROOT_LIFECYCLE.current_root(1) == new_root
            && ROOT_LIFECYCLE.current_incarnation(1) == new_incarnation
    });
    stop_target(&target, step_base.saturating_add(8));
    drop(target);
    drop(spaces);
    kprintln!("km01-a02: recycled-root ok");
}

fn monitor() {
    if sched::smp::online_cpus() < 3 {
        fail(1);
    }
    if sched::spawn_kernel_on(2, "km01-a02-destroy", destroyer_entry).is_err() {
        fail(2);
    }
    wait_until(3, || DESTROY_READY.load(Ordering::Acquire));

    run_incoming_destruction(SwitchStage::AfterTerminalHandoff, false, 10);
    run_incoming_destruction(SwitchStage::TransitionPublished, false, 26);
    run_incoming_destruction(SwitchStage::BeforeFinalSync, false, 42);
    run_incoming_destruction(SwitchStage::AfterFinalSync, true, 58);

    run_outgoing_destruction(SwitchStage::AfterTerminalHandoff, 74);
    run_outgoing_destruction(SwitchStage::TransitionPublished, 90);
    run_outgoing_destruction(SwitchStage::BeforeFinalSync, 106);
    run_outgoing_destruction(SwitchStage::AfterFinalSync, 122);

    run_lease_quarantine(138);
    run_refusal(146);
    run_irq_state(154);
    run_recycled_root(168);

    kprintln!("km01-a02: ok");
    boot::exit_qemu(0x10);
}

/// Run the KM01-A02 root switch/destruction race self-test; exits QEMU on success or failure.
pub fn run() -> ! {
    if sched::spawn_kernel_on(0, "km01-a02-monitor", monitor).is_err() {
        fail(200);
    }
    sched::start()
}
