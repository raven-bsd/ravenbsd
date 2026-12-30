// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `selftest=km01-a05`: temporary root activation through the complete lifetime protocol.
//!
//! A robust-list worker on CPU 1 is spawned on a signed saved root and temporarily activates a
//! distinct target process root. The monitor on CPU 0 pauses the production temporary protocol
//! at the activation and restoration boundaries, checks the installed hardware root and the
//! root-target snapshot, and synchronizes external unmap, capture teardown and process
//! destruction against the borrowed temporary root. x86-64 additionally suspends the production
//! software page-table reader guard inside the temporary walk and proves detached table frames
//! stay allocator-unavailable until the reader leaves its guard.

use alloc::sync::Arc;
#[cfg(target_arch = "x86_64")]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, Ordering};

use raven_abi::types::{futex, prot};
#[cfg(target_arch = "x86_64")]
use raven_rmm::PhysAddr;
use raven_rmm::VirtAddr;
#[cfg(target_arch = "x86_64")]
use raven_rmm::X86_64Encoding as TestEncoding;

use crate::boot;
use crate::ipc::capture::{self, Capture};
use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::frame;
#[cfg(target_arch = "x86_64")]
use crate::memory::paging;
use crate::memory::root_lifecycle::{ROOT_LIFECYCLE, RootIncarnation};
#[cfg(target_arch = "x86_64")]
use crate::memory::table_reader;
use crate::memory::temporary_root::{
    TemporaryRootStage, arm_temporary_root_pause, disarm_temporary_root_pause,
    release_temporary_root_pause, temporary_root_pause_hardware_root, temporary_root_pause_reached,
};
use crate::memory::uspace::{self, UserAddressSpace};
use crate::process::{self, Process, robust};
use crate::sched;
use crate::sched::sleep;
use crate::sched::thread::{Thread, ThreadState};
use crate::time;

const PAGE: u64 = 4096;
const ROBUST_HEAD_SIZE: u64 = 24;
const WAIT_NS: u64 = 5_000_000_000;
const HEAD_BASE: u64 = 0x0000_0004_0000_0000;
const PHASE_STRIDE: u64 = 0x0000_0001_0000_0000;

static WORKER_DONE: AtomicBool = AtomicBool::new(false);
static DESTROY_TARGET: spin::Mutex<Option<Arc<Process>>> = spin::Mutex::new(None);

#[cfg(target_arch = "x86_64")]
static FROZEN_FREE: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "x86_64")]
static CONTROLLER_READY: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static CONTROLLER_DONE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static CASE_START: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static DETACHED_FRAMES: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

fn fail(step: u32) -> ! {
    kprintln!("km01-a05: failed step={step}");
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

fn kernel_process() -> Arc<Process> {
    match sched::kernel_process() {
        Some(process) => process,
        None => fail(1),
    }
}

fn kernel_root() -> (u64, RootIncarnation) {
    let root = match sched::kernel_cr3() {
        Some(root) => root,
        None => fail(2),
    };
    let incarnation = match sched::kernel_root_incarnation() {
        Some(incarnation) => incarnation,
        None => fail(3),
    };
    (root, incarnation)
}

fn new_space(step: u32) -> UserAddressSpace {
    match AddressSpace::new() {
        Ok(space) => UserAddressSpace::new(space),
        Err(_) => fail(step),
    }
}

fn cpu1_bit() -> u64 {
    1u64.checked_shl(1).unwrap_or(0)
}

fn mask_has_cpu1(root: u64) -> bool {
    ROOT_LIFECYCLE.root_target_mask(root) & cpu1_bit() != 0
}

fn hardware_matches(root: u64) -> bool {
    let observed = temporary_root_pause_hardware_root() & !0xfff;
    observed == (root & !0xfff)
}

fn phase_address(phase: u64) -> u64 {
    HEAD_BASE.saturating_add(phase.saturating_mul(PHASE_STRIDE))
}

fn write_robust_head(space: &mut UserAddressSpace, address: u64, step: u32) {
    let mut head = [0u8; ROBUST_HEAD_SIZE as usize];
    let next = address.saturating_add(16);
    head[..8].copy_from_slice(&next.to_le_bytes());
    head[8..16].copy_from_slice(&0i64.to_le_bytes());
    // At `next` the following pointer returns to the head; the futex word at `next` (offset
    // zero) is the low 32 bits of this pointer and is overwritten with OWNER_DIED by the walk.
    head[16..24].copy_from_slice(&address.to_le_bytes());
    if space.write_user(address, &head).is_err() {
        fail(step);
    }
}

fn map_robust_head(process: &Arc<Process>, address: u64, step: u32) {
    let mut guard = process.address_space.lock();
    let Some(space) = guard.as_mut() else {
        fail(step);
    };
    if space
        .map_anonymous(address, PAGE, (prot::READ | prot::WRITE) as u8)
        .is_err()
    {
        fail(step.saturating_add(1));
    }
    write_robust_head(space, address, step.saturating_add(2));
}

fn target_binding(process: &Arc<Process>, step: u32) -> (u64, RootIncarnation) {
    let guard = process.address_space.lock();
    let Some(space) = guard.as_ref() else {
        fail(step);
    };
    (space.root().0, space.root_incarnation())
}

fn register_entry(process: &Arc<Process>, address: u64, step: u32) {
    if robust::register_for_selftest(
        process.id,
        10_000u64.saturating_add(address & 0xffff),
        address,
        ROBUST_HEAD_SIZE,
    )
    .is_err()
    {
        fail(step);
    }
}

fn worker_walk_kernel() {
    let process = kernel_process();
    robust::walk_process(&process);
    WORKER_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn worker_walk_target() {
    let target = DESTROY_TARGET.lock().clone();
    if let Some(process) = target {
        robust::walk_process(&process);
    }
    WORKER_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn spawn_worker(
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    entry: fn(),
    step: u32,
) -> Arc<Thread> {
    WORKER_DONE.store(false, Ordering::Release);
    match super::selftest_roots::spawn_on_root(
        1,
        "km01-a05-worker",
        entry,
        saved_root,
        saved_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step),
    }
}

fn wait_worker_done(worker: &Arc<Thread>, step: u32) {
    let (root, incarnation) = kernel_root();
    wait_until(step, || {
        WORKER_DONE.load(Ordering::Acquire)
            && worker.state() == ThreadState::Dead
            && ROOT_LIFECYCLE.current_root(1) == root
            && ROOT_LIFECYCLE.current_incarnation(1) == incarnation
            && !ROOT_LIFECYCLE.switch_in_progress_references(incarnation)
    });
}

fn finish_paused_worker(worker: &Arc<Thread>, step: u32) {
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_worker_done(worker, step);
}

fn physical_u32(physical: frame::PhysAddr, offset: usize, step: u32) -> u32 {
    let base = frame::phys_to_virt(physical);
    if base.is_null() {
        fail(step);
    }
    // SAFETY: `physical` is aligned frame memory retained by the active borrow or a test-owned
    // root; `offset + 4` stays inside one 4 KiB page.
    let value = unsafe { core::ptr::read_unaligned(base.add(offset).cast::<u32>()) };
    u32::from_le(value)
}

fn unmap_range(process: &Arc<Process>, start: u64, len: u64, step: u32) -> bool {
    let deferred = {
        let mut guard = process.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step);
        };
        match space.unmap(start, len) {
            Ok(deferred) => deferred,
            Err(_) => fail(step.saturating_add(1)),
        }
    };
    deferred.finish()
}

fn check_borrows(target: RootIncarnation, saved: RootIncarnation, expected: u32, step: u32) {
    if ROOT_LIFECYCLE.borrow_count(target) != expected
        || ROOT_LIFECYCLE.borrow_count(saved) != expected
    {
        fail(step);
    }
}

fn run_activation_boundary(
    target: &Arc<Process>,
    target_root: u64,
    target_incarnation: RootIncarnation,
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let head = phase_address(phase);
    map_robust_head(target, head, step);
    register_entry(target, head, step.saturating_add(1));
    arm_temporary_root_pause(1, TemporaryRootStage::BeforeActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_kernel,
        step.saturating_add(2),
    );
    wait_until(step.saturating_add(3), temporary_root_pause_reached);
    if !hardware_matches(saved_root)
        || ROOT_LIFECYCLE.current_root(1) != saved_root
        || ROOT_LIFECYCLE.current_incarnation(1) != saved_incarnation
        || !mask_has_cpu1(saved_root)
        || mask_has_cpu1(target_root)
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
        || ROOT_LIFECYCLE.borrow_count(saved_incarnation) != 1
    {
        fail(step.saturating_add(4));
    }
    finish_paused_worker(&worker, step.saturating_add(5));
    check_borrows(
        target_incarnation,
        saved_incarnation,
        0,
        step.saturating_add(6),
    );
    kprintln!("km01-a05: activation-boundary ok");
}

fn run_active_boundary(
    target: &Arc<Process>,
    target_root: u64,
    target_incarnation: RootIncarnation,
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let head = phase_address(phase);
    map_robust_head(target, head, step);
    register_entry(target, head, step.saturating_add(1));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_kernel,
        step.saturating_add(2),
    );
    wait_until(step.saturating_add(3), temporary_root_pause_reached);
    if !hardware_matches(target_root)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || !mask_has_cpu1(target_root)
        || mask_has_cpu1(saved_root)
    {
        fail(step.saturating_add(4));
    }
    check_borrows(
        target_incarnation,
        saved_incarnation,
        1,
        step.saturating_add(5),
    );
    finish_paused_worker(&worker, step.saturating_add(6));
    check_borrows(
        target_incarnation,
        saved_incarnation,
        0,
        step.saturating_add(7),
    );
    kprintln!("km01-a05: temporary-activation ok");
}

fn run_restore_boundary(
    target: &Arc<Process>,
    target_root: u64,
    target_incarnation: RootIncarnation,
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    // Before restore: the walk finished but the target root is still installed and borrowed.
    let head = phase_address(phase);
    map_robust_head(target, head, step);
    register_entry(target, head, step.saturating_add(1));
    arm_temporary_root_pause(1, TemporaryRootStage::BeforeRestore);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_kernel,
        step.saturating_add(2),
    );
    wait_until(step.saturating_add(3), temporary_root_pause_reached);
    if !hardware_matches(target_root)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || !mask_has_cpu1(target_root)
        || mask_has_cpu1(saved_root)
    {
        fail(step.saturating_add(4));
    }
    check_borrows(
        target_incarnation,
        saved_incarnation,
        1,
        step.saturating_add(5),
    );
    finish_paused_worker(&worker, step.saturating_add(6));
    check_borrows(
        target_incarnation,
        saved_incarnation,
        0,
        step.saturating_add(7),
    );

    // After restore: the saved root is installed and published again while borrows live until
    // the temporary protocol guard returns.
    let head = phase_address(phase.saturating_add(1));
    map_robust_head(target, head, step.saturating_add(8));
    register_entry(target, head, step.saturating_add(9));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterRestore);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_kernel,
        step.saturating_add(10),
    );
    wait_until(step.saturating_add(11), temporary_root_pause_reached);
    if !hardware_matches(saved_root)
        || ROOT_LIFECYCLE.current_root(1) != saved_root
        || ROOT_LIFECYCLE.current_incarnation(1) != saved_incarnation
        || !mask_has_cpu1(saved_root)
        || mask_has_cpu1(target_root)
    {
        fail(step.saturating_add(12));
    }
    check_borrows(
        target_incarnation,
        saved_incarnation,
        1,
        step.saturating_add(13),
    );
    finish_paused_worker(&worker, step.saturating_add(14));
    check_borrows(
        target_incarnation,
        saved_incarnation,
        0,
        step.saturating_add(15),
    );
    kprintln!("km01-a05: restore-boundary ok");
}

fn run_external_unmap(
    target: &Arc<Process>,
    target_root: u64,
    target_incarnation: RootIncarnation,
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let head = phase_address(phase);
    map_robust_head(target, head, step);
    register_entry(target, head, step.saturating_add(1));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_kernel,
        step.saturating_add(2),
    );
    wait_until(step.saturating_add(3), temporary_root_pause_reached);
    if !hardware_matches(target_root) || !mask_has_cpu1(target_root) {
        fail(step.saturating_add(4));
    }
    let flush_before = crate::sched::smp::shootdown::flush_count(1);
    if !unmap_range(target, head, PAGE, step.saturating_add(5)) {
        fail(step.saturating_add(6));
    }
    let flush_after = crate::sched::smp::shootdown::flush_count(1);
    if flush_after <= flush_before {
        fail(step.saturating_add(7));
    }
    if ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
    {
        fail(step.saturating_add(8));
    }
    finish_paused_worker(&worker, step.saturating_add(9));
    check_borrows(
        target_incarnation,
        saved_incarnation,
        0,
        step.saturating_add(10),
    );
    kprintln!("km01-a05: external-unmap ok");
}

fn run_capture_teardown(
    target: &Arc<Process>,
    target_root: u64,
    target_incarnation: RootIncarnation,
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let head = phase_address(phase);
    map_robust_head(target, head, step);
    register_entry(target, head, step.saturating_add(1));
    let capture: Capture = match capture::create_kernel(target, target, PAGE) {
        Ok(capture) => capture,
        Err(_) => fail(step.saturating_add(2)),
    };
    if capture::frames_in_use() == 0 {
        fail(step.saturating_add(3));
    }
    arm_temporary_root_pause(1, TemporaryRootStage::BeforeRestore);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_kernel,
        step.saturating_add(4),
    );
    wait_until(step.saturating_add(5), temporary_root_pause_reached);
    if !hardware_matches(target_root)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || !mask_has_cpu1(target_root)
    {
        fail(step.saturating_add(6));
    }
    let flush_before = crate::sched::smp::shootdown::flush_count(1);
    drop(capture);
    let flush_after = crate::sched::smp::shootdown::flush_count(1);
    if flush_after <= flush_before || capture::frames_in_use() != 0 {
        fail(step.saturating_add(7));
    }
    finish_paused_worker(&worker, step.saturating_add(8));
    check_borrows(
        target_incarnation,
        saved_incarnation,
        0,
        step.saturating_add(9),
    );
    kprintln!("km01-a05: capture-teardown ok");
}

fn run_process_destruction(
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let target = match process::new_empty_process() {
        Ok(process) => process,
        Err(_) => fail(step),
    };
    let head = phase_address(phase);
    map_robust_head(&target, head, step.saturating_add(1));
    register_entry(&target, head, step.saturating_add(2));
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(3));
    let head_physical = {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(4));
        };
        let mut mapper = match space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(step.saturating_add(5)),
        };
        let Some(virt) = VirtAddr::new(head) else {
            fail(step.saturating_add(6));
        };
        match mapper.translate(virt) {
            Some((physical, _, _)) => physical,
            None => fail(step.saturating_add(7)),
        }
    };
    let original_word = physical_u32(frame::PhysAddr(head_physical.0), 16, step.saturating_add(7));
    let expected_word = (original_word & !futex::OWNER_TID) | futex::OWNER_DIED;
    *DESTROY_TARGET.lock() = Some(Arc::clone(&target));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_target,
        step.saturating_add(8),
    );
    wait_until(step.saturating_add(9), temporary_root_pause_reached);
    if !hardware_matches(target_root)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || !mask_has_cpu1(target_root)
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
        || ROOT_LIFECYCLE.borrow_count(saved_incarnation) != 1
    {
        fail(step.saturating_add(10));
    }
    let refused_before = crate::memory::table_retire::refused_root_teardowns();
    let quarantined_before = uspace::quarantined_roots();
    let retained_before = uspace::retained_borrowed_spaces();
    let free_before = frame::stats().free_bytes;
    let space = target.address_space.lock().take();
    drop(space);
    if crate::memory::table_retire::refused_root_teardowns().saturating_sub(refused_before) != 1
        || uspace::quarantined_roots().saturating_sub(quarantined_before) != 1
        || uspace::retained_borrowed_spaces().saturating_sub(retained_before) != 1
        || frame::stats().free_bytes != free_before
        || !frame::is_table_frame(frame::PhysAddr(target_root))
        || !ROOT_LIFECYCLE.validate_active_binding(target_root, target_incarnation)
        || !ROOT_LIFECYCLE.has_borrows(target_incarnation)
    {
        fail(step.saturating_add(11));
    }
    finish_paused_worker(&worker, step.saturating_add(12));
    let observed_word = physical_u32(
        frame::PhysAddr(head_physical.0),
        16,
        step.saturating_add(13),
    );
    if observed_word != expected_word
        || ROOT_LIFECYCLE.has_borrows(target_incarnation)
        || !ROOT_LIFECYCLE.validate_active_binding(target_root, target_incarnation)
    {
        fail(step.saturating_add(13));
    }
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(target);
    drop(worker);
    kprintln!("km01-a05: process-destruction ok retained=1 refused=1");
}

#[cfg(target_arch = "x86_64")]
fn table_path(root: PhysAddr, address: u64, step: u32) -> [u64; 3] {
    if VirtAddr::new(address).is_none() {
        fail(step);
    }
    let (path, error) = paging::collect_table_path::<TestEncoding>(root, address);
    if error.is_some() || path.len() != 3 {
        fail(step.saturating_add(1));
    }
    let mut frames = [0u64; 3];
    for (slot, child) in frames.iter_mut().zip(path.iter()) {
        *slot = child.0;
    }
    frames
}

#[cfg(target_arch = "x86_64")]
fn controller_entry() {
    CONTROLLER_READY.store(true, Ordering::Release);
    let start = time::now_ns();
    while !CASE_START.load(Ordering::Acquire) {
        if time::now_ns().saturating_sub(start) > WAIT_NS {
            fail(900);
        }
        core::hint::spin_loop();
    }
    loop {
        let (_, waited, done) = table_reader::trace_snapshot();
        if waited != 0 {
            let frozen = FROZEN_FREE.load(Ordering::Acquire);
            if frame::stats().free_bytes != frozen.saturating_add(PAGE) {
                fail(901);
            }
            let mut probes = [frame::PhysAddr(0); 8];
            let mut count = 0usize;
            while count < probes.len() {
                let Some(probe) = frame::alloc_zeroed_frame() else {
                    break;
                };
                if let Some(slot) = probes.get_mut(count) {
                    *slot = probe;
                }
                count = count.saturating_add(1);
                if DETACHED_FRAMES
                    .iter()
                    .any(|slot| slot.load(Ordering::Acquire) == probe.0)
                {
                    fail(902);
                }
            }
            for probe in probes.iter().take(count) {
                let _ = frame::free_frame(*probe);
            }
            table_reader::release_reader_pause();
            CONTROLLER_DONE.store(true, Ordering::Release);
            sched::exit_thread(0);
        }
        if done != 0 {
            fail(903);
        }
        if time::now_ns().saturating_sub(start) > WAIT_NS {
            fail(904);
        }
        core::hint::spin_loop();
    }
}

#[cfg(target_arch = "x86_64")]
fn run_reader_guard(
    target: &Arc<Process>,
    target_root: u64,
    target_incarnation: RootIncarnation,
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let head = phase_address(phase);
    map_robust_head(target, head, step);
    register_entry(target, head, step.saturating_add(1));
    let tables = table_path(PhysAddr(target_root), head, step.saturating_add(2));
    FROZEN_FREE.store(0, Ordering::Release);
    CONTROLLER_READY.store(false, Ordering::Release);
    CONTROLLER_DONE.store(false, Ordering::Release);
    CASE_START.store(false, Ordering::Release);
    for (slot, value) in DETACHED_FRAMES.iter().zip(tables.iter()) {
        slot.store(*value, Ordering::Release);
    }
    table_reader::arm_reader_pause(PhysAddr(tables[0]));
    let controller = match sched::spawn_kernel_on(2, "km01-a05-ctl", controller_entry) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(3)),
    };
    wait_until(step.saturating_add(4), || {
        CONTROLLER_READY.load(Ordering::Acquire)
    });
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_kernel,
        step.saturating_add(5),
    );
    wait_until(step.saturating_add(6), table_reader::pause_entered);
    if table_reader::pause_timed_out()
        || !ROOT_LIFECYCLE.has_borrows(target_incarnation)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || !mask_has_cpu1(target_root)
    {
        fail(step.saturating_add(7));
    }
    FROZEN_FREE.store(frame::stats().free_bytes, Ordering::Release);
    table_reader::trace_arm();
    let flush_before = crate::sched::smp::shootdown::flush_count(1);
    CASE_START.store(true, Ordering::Release);
    let completed = unmap_range(target, head, PAGE, step.saturating_add(8));
    let flush_after = crate::sched::smp::shootdown::flush_count(1);
    wait_until(step.saturating_add(9), || {
        CONTROLLER_DONE.load(Ordering::Acquire)
    });
    wait_worker_done(&worker, step.saturating_add(10));
    let (_, waited, done) = table_reader::trace_snapshot();
    table_reader::trace_disarm();
    table_reader::disarm_reader_pause();
    if !completed
        || flush_after <= flush_before
        || waited == 0
        || done == 0
        || table_reader::pause_timed_out()
    {
        fail(step.saturating_add(11));
    }
    wait_until(step.saturating_add(12), || {
        controller.state() == ThreadState::Dead
    });
    check_borrows(
        target_incarnation,
        saved_incarnation,
        0,
        step.saturating_add(13),
    );
    drop(worker);
    drop(controller);
    kprintln!("km01-a05: reader-guard ok");
}

fn monitor() {
    if sched::smp::online_cpus() < 3 {
        fail(10);
    }
    let target = kernel_process();
    let target_space = new_space(11);
    let previous = target.address_space.lock().replace(target_space);
    if previous.is_some() {
        fail(12);
    }
    let saved_space = new_space(13);
    let saved_root = saved_space.root().0;
    let saved_incarnation = saved_space.root_incarnation();
    let (target_root, target_incarnation) = target_binding(&target, 14);

    run_activation_boundary(
        &target,
        target_root,
        target_incarnation,
        saved_root,
        saved_incarnation,
        0,
        20,
    );
    run_active_boundary(
        &target,
        target_root,
        target_incarnation,
        saved_root,
        saved_incarnation,
        1,
        40,
    );
    run_restore_boundary(
        &target,
        target_root,
        target_incarnation,
        saved_root,
        saved_incarnation,
        2,
        60,
    );
    run_external_unmap(
        &target,
        target_root,
        target_incarnation,
        saved_root,
        saved_incarnation,
        4,
        90,
    );
    run_capture_teardown(
        &target,
        target_root,
        target_incarnation,
        saved_root,
        saved_incarnation,
        5,
        110,
    );
    run_process_destruction(saved_root, saved_incarnation, 7, 130);
    #[cfg(target_arch = "x86_64")]
    run_reader_guard(
        &target,
        target_root,
        target_incarnation,
        saved_root,
        saved_incarnation,
        6,
        150,
    );

    let taken = target.address_space.lock().take();
    drop(taken);
    drop(saved_space);
    kprintln!("km01-a05: ok");
    boot::exit_qemu(0x10);
}

/// Run the KM01-A05 temporary-root activation self-test; exits QEMU on success or failure.
pub fn run() -> ! {
    if sched::spawn_kernel_on(0, "km01-a05-monitor", monitor).is_err() {
        fail(200);
    }
    sched::start()
}
