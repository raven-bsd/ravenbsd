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
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{futex, prot};
use raven_kmem::Shared as MemShared;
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
use crate::process::handle::{FillFrame, MemObject};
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
static DESTROY_SPACE: spin::Mutex<Option<UserAddressSpace>> = spin::Mutex::new(None);
static DESTROY_READY: AtomicBool = AtomicBool::new(false);
static DESTROY_GO: AtomicBool = AtomicBool::new(false);
static DESTROY_STARTED: AtomicBool = AtomicBool::new(false);
static DESTROY_DONE: AtomicBool = AtomicBool::new(false);
static WAITER_READY: AtomicBool = AtomicBool::new(false);
static WAITER_DONE: AtomicBool = AtomicBool::new(false);
static WAITER_STATUS: AtomicI32 = AtomicI32::new(i32::MIN);
static WAIT_ADDRESS: AtomicU64 = AtomicU64::new(0);
static WAIT_EXPECTED: AtomicU32 = AtomicU32::new(0);
static ACTIVE_RELEASE_SPACE: spin::Mutex<Option<UserAddressSpace>> = spin::Mutex::new(None);
static ACTIVE_RELEASE_STARTED: AtomicBool = AtomicBool::new(false);
static ACTIVE_RELEASE_DONE: AtomicBool = AtomicBool::new(false);
static BORROW_ROOT: AtomicU64 = AtomicU64::new(0);
static BORROW_INCARNATION: AtomicU64 = AtomicU64::new(0);
static BORROWER_DONE: AtomicBool = AtomicBool::new(false);
static WORKER_STARTED: AtomicBool = AtomicBool::new(false);
static REVOKE_OBJECT: spin::Mutex<Option<MemShared<MemObject>>> = spin::Mutex::new(None);
static REVOKE_DONE: AtomicBool = AtomicBool::new(false);
static REVOKE_STATUS: AtomicI32 = AtomicI32::new(i32::MIN);
static RETRY_INCARNATION: AtomicU64 = AtomicU64::new(0);
static RETRY_STARTED: AtomicBool = AtomicBool::new(false);
static RETRY_DONE: AtomicBool = AtomicBool::new(false);
static RETRY_OK: AtomicBool = AtomicBool::new(false);
static DEPARTURE_ROOT: AtomicU64 = AtomicU64::new(0);
static DEPARTURE_INCARNATION: AtomicU64 = AtomicU64::new(0);
static DEPARTURE_READY: AtomicBool = AtomicBool::new(false);
static DEPARTURE_DROP_GO: AtomicBool = AtomicBool::new(false);
static DEPARTURE_DROPPED: AtomicBool = AtomicBool::new(false);
static DEPARTURE_RELEASE: AtomicBool = AtomicBool::new(false);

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

fn write_robust_head_with_word(space: &mut UserAddressSpace, address: u64, word: u32, step: u32) {
    write_robust_head(space, address, step);
    let offset = 16i64;
    if space
        .write_user(address.saturating_add(8), &offset.to_le_bytes())
        .is_err()
        || space
            .write_user(address.saturating_add(32), &word.to_le_bytes())
            .is_err()
    {
        fail(step.saturating_add(1));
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
        10_000u64.saturating_add((address >> 24) & 0xffff),
        address,
        ROBUST_HEAD_SIZE,
    )
    .is_err()
    {
        fail(step);
    }
}

fn worker_walk_kernel() {
    WORKER_STARTED.store(true, Ordering::Release);
    let process = kernel_process();
    robust::walk_process(&process);
    WORKER_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn worker_walk_target() {
    WORKER_STARTED.store(true, Ordering::Release);
    let target = DESTROY_TARGET.lock().clone();
    if let Some(process) = target {
        robust::walk_process(&process);
    }
    WORKER_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn destroyer_entry() {
    DESTROY_READY.store(true, Ordering::Release);
    while !DESTROY_GO.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let space = DESTROY_SPACE.lock().take();
    DESTROY_STARTED.store(true, Ordering::Release);
    drop(space);
    DESTROY_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn start_destroyer(step: u32) -> Arc<Thread> {
    DESTROY_READY.store(false, Ordering::Release);
    DESTROY_GO.store(false, Ordering::Release);
    DESTROY_STARTED.store(false, Ordering::Release);
    DESTROY_DONE.store(false, Ordering::Release);
    let thread = match sched::spawn_kernel_on(2, "km01-a05-destroy", destroyer_entry) {
        Ok(thread) => thread,
        Err(_) => fail(step),
    };
    wait_until(step.saturating_add(1), || {
        DESTROY_READY.load(Ordering::Acquire)
    });
    thread
}

fn queue_space_destruction(space: UserAddressSpace, step: u32) {
    {
        let mut slot = DESTROY_SPACE.lock();
        if slot.is_some() {
            fail(step);
        }
        *slot = Some(space);
    }
    DESTROY_GO.store(true, Ordering::Release);
}

fn wait_destroyer_started(step: u32) {
    wait_until(step, || DESTROY_STARTED.load(Ordering::Acquire));
}

fn wait_destroyer_done(destroyer: &Arc<Thread>, step: u32) {
    wait_until(step, || {
        DESTROY_DONE.load(Ordering::Acquire) && destroyer.state() == ThreadState::Dead
    });
}

fn waiter_entry() {
    WAITER_READY.store(true, Ordering::Release);
    let status = match crate::syscall::futex::selftest_wait_address(
        WAIT_ADDRESS.load(Ordering::Acquire),
        WAIT_EXPECTED.load(Ordering::Acquire),
        WAIT_NS,
    ) {
        Ok(0) => 0,
        Ok(_) => i32::MAX,
        Err(error) => i32::from(error.0),
    };
    WAITER_STATUS.store(status, Ordering::Release);
    WAITER_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn word_after_owner_died(address: u64) -> u32 {
    let original = address as u32;
    (original & !futex::OWNER_TID) | futex::OWNER_DIED
}

fn spawn_worker_cpu(
    cpu: usize,
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    entry: fn(),
    step: u32,
) -> Arc<Thread> {
    WORKER_DONE.store(false, Ordering::Release);
    WORKER_STARTED.store(false, Ordering::Release);
    match super::selftest_roots::spawn_on_root(
        cpu,
        "km01-a05-worker",
        entry,
        saved_root,
        saved_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step),
    }
}

fn spawn_worker(
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    entry: fn(),
    step: u32,
) -> Arc<Thread> {
    spawn_worker_cpu(1, saved_root, saved_incarnation, entry, step)
}

fn borrower_entry() {
    let root = BORROW_ROOT.load(Ordering::Acquire);
    let incarnation = RootIncarnation::from_raw(BORROW_INCARNATION.load(Ordering::Acquire));
    if let Some(borrow) = ROOT_LIFECYCLE.borrow_root(root, incarnation) {
        let _ = uspace::with_borrowed_user_root(borrow, || {});
    }
    BORROWER_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn active_release_entry() {
    ACTIVE_RELEASE_STARTED.store(true, Ordering::Release);
    let space = ACTIVE_RELEASE_SPACE.lock().take();
    if let Some(space) = space {
        space.release();
    }
    ACTIVE_RELEASE_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn revoke_writer_entry() {
    let object = REVOKE_OBJECT.lock().clone();
    let status = match object {
        Some(object) => match uspace::revoke_backing_pages(&object, 0) {
            Ok(()) => 0,
            Err(error) => i32::from(error.0),
        },
        None => i32::from(Errno::EINVAL.0),
    };
    REVOKE_STATUS.store(status, Ordering::Release);
    REVOKE_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn retry_quarantined_entry() {
    RETRY_STARTED.store(true, Ordering::Release);
    let incarnation = RootIncarnation::from_raw(RETRY_INCARNATION.load(Ordering::Acquire));
    let ok = uspace::retry_quarantined_destruction(incarnation);
    RETRY_OK.store(ok, Ordering::Release);
    RETRY_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn departure_borrower_entry() {
    let root = DEPARTURE_ROOT.load(Ordering::Acquire);
    let incarnation = RootIncarnation::from_raw(DEPARTURE_INCARNATION.load(Ordering::Acquire));
    if let Some(borrow) = ROOT_LIFECYCLE.borrow_root(root, incarnation) {
        DEPARTURE_READY.store(true, Ordering::Release);
        while !DEPARTURE_DROP_GO.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
        drop(borrow);
    }
    DEPARTURE_DROPPED.store(true, Ordering::Release);
    while !DEPARTURE_RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    sched::exit_thread(0);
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

fn translate_process(process: &Arc<Process>, address: u64, step: u32) -> raven_rmm::PhysAddr {
    let mut guard = process.address_space.lock();
    let Some(space) = guard.as_mut() else {
        fail(step);
    };
    let mut mapper = match space.mapper() {
        Ok(mapper) => mapper,
        Err(_) => fail(step.saturating_add(1)),
    };
    let Some(virt) = VirtAddr::new(address) else {
        fail(step.saturating_add(2));
    };
    match mapper.translate(virt) {
        Some((physical, _, _)) => physical,
        None => fail(step.saturating_add(3)),
    }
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
    *DESTROY_TARGET.lock() = Some(Arc::clone(&target));
    let destroyer = start_destroyer(step.saturating_add(4));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_target,
        step.saturating_add(5),
    );
    wait_until(step.saturating_add(6), temporary_root_pause_reached);
    if !hardware_matches(target_root)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || !mask_has_cpu1(target_root)
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
        || ROOT_LIFECYCLE.borrow_count(saved_incarnation) != 1
    {
        fail(step.saturating_add(7));
    }
    let refused_before = crate::memory::table_retire::refused_root_teardowns();
    let quarantined_before = uspace::quarantined_roots();
    let free_before = frame::stats().free_bytes;
    let space = target.address_space.lock().take();
    let Some(space) = space else {
        fail(step.saturating_add(8));
    };
    queue_space_destruction(space, step.saturating_add(9));
    wait_destroyer_started(step.saturating_add(10));
    wait_until(step.saturating_add(11), || {
        ROOT_LIFECYCLE.is_retiring(target_incarnation)
    });
    if ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
        || frame::stats().free_bytes != free_before
        || !frame::is_table_frame(frame::PhysAddr(target_root))
    {
        fail(step.saturating_add(12));
    }
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_worker_done(&worker, step.saturating_add(13));
    wait_destroyer_done(&destroyer, step.saturating_add(14));
    if ROOT_LIFECYCLE.validate_binding(target_root, target_incarnation)
        || ROOT_LIFECYCLE.is_retiring(target_incarnation)
        || ROOT_LIFECYCLE.has_borrows(target_incarnation)
        || frame::is_table_frame(frame::PhysAddr(target_root))
        || frame::stats().free_bytes <= free_before
        || crate::memory::table_retire::refused_root_teardowns().saturating_sub(refused_before) != 0
        || uspace::quarantined_roots().saturating_sub(quarantined_before) != 0
    {
        fail(step.saturating_add(15));
    }
    drop(destroyer);
    drop(worker);
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(target);

    // Repeated allocation past MAX_ROOTS proves the registration slot and frame were reclaimed
    // exactly once with no manual retry and no permanent registration leak.
    let mut cycle = 0usize;
    while cycle < 1030 {
        let space = match AddressSpace::new() {
            Ok(space) => space,
            Err(_) => fail(step.saturating_add(16)),
        };
        let root = space.root().0;
        let incarnation = space.root_incarnation();
        drop(space);
        if ROOT_LIFECYCLE.validate_binding(root, incarnation)
            || ROOT_LIFECYCLE.is_retiring(incarnation)
        {
            fail(step.saturating_add(17));
        }
        cycle = cycle.saturating_add(1);
    }
    kprintln!("km01-a05: deferred-reclamation ok");
}

fn run_saved_root_destruction(
    target: &Arc<Process>,
    target_root: u64,
    target_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let head = phase_address(phase);
    map_robust_head(target, head, step);
    register_entry(target, head, step.saturating_add(1));
    let saved = new_space(step.saturating_add(2));
    let saved_root = saved.root().0;
    let saved_incarnation = saved.root_incarnation();
    let destroyer = start_destroyer(step.saturating_add(3));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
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
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
        || ROOT_LIFECYCLE.borrow_count(saved_incarnation) != 1
    {
        fail(step.saturating_add(6));
    }
    let free_before = frame::stats().free_bytes;
    queue_space_destruction(saved, step.saturating_add(7));
    wait_destroyer_started(step.saturating_add(8));
    wait_until(step.saturating_add(9), || {
        ROOT_LIFECYCLE.is_retiring(saved_incarnation)
    });
    if ROOT_LIFECYCLE.borrow_count(saved_incarnation) != 1
        || frame::stats().free_bytes != free_before
        || !frame::is_table_frame(frame::PhysAddr(saved_root))
    {
        fail(step.saturating_add(10));
    }
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_worker_done(&worker, step.saturating_add(11));
    wait_destroyer_done(&destroyer, step.saturating_add(12));
    if ROOT_LIFECYCLE.validate_binding(saved_root, saved_incarnation)
        || ROOT_LIFECYCLE.is_retiring(saved_incarnation)
        || frame::is_table_frame(frame::PhysAddr(saved_root))
        || frame::stats().free_bytes <= free_before
        || !ROOT_LIFECYCLE.validate_active_binding(target_root, target_incarnation)
    {
        fail(step.saturating_add(13));
    }
    drop(destroyer);
    drop(worker);
    kprintln!("km01-a05: saved-root-reclamation ok");
}

fn run_shared_backing_shrink(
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
    let object = match MemObject::new_paged(1, &kernel_process()) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let fill = match FillFrame::new() {
        Ok(fill) => fill,
        Err(_) => fail(step.saturating_add(2)),
    };
    if object.supply_frame(0, fill, None).is_err() {
        fail(step.saturating_add(3));
    }
    let Some(physical) = object.frame_at(0) else {
        fail(step.saturating_add(4));
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(5));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(6));
        }
        write_robust_head(space, head, step.saturating_add(7));
    }
    register_entry(&target, head, step.saturating_add(8));
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(9));
    *DESTROY_TARGET.lock() = Some(Arc::clone(&target));
    let destroyer = start_destroyer(step.saturating_add(10));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_target,
        step.saturating_add(11),
    );
    wait_until(step.saturating_add(12), temporary_root_pause_reached);
    if !hardware_matches(target_root)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
    {
        fail(step.saturating_add(13));
    }
    let free_before = frame::stats().free_bytes;
    let space = target.address_space.lock().take();
    let Some(space) = space else {
        fail(step.saturating_add(14));
    };
    queue_space_destruction(space, step.saturating_add(15));
    wait_destroyer_started(step.saturating_add(16));
    wait_until(step.saturating_add(17), || {
        ROOT_LIFECYCLE.is_retiring(target_incarnation)
    });
    if uspace::revoke_backing_pages(&object, 0) != Err(Errno::EIO)
        || object.frame_at(0) != Some(physical)
        || frame::stats().free_bytes != free_before
    {
        fail(step.saturating_add(18));
    }
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_worker_done(&worker, step.saturating_add(19));
    wait_destroyer_done(&destroyer, step.saturating_add(20));
    if ROOT_LIFECYCLE.validate_binding(target_root, target_incarnation)
        || ROOT_LIFECYCLE.has_borrows(target_incarnation)
        || uspace::revoke_backing_pages(&object, 0) != Ok(())
        || object.frame_at(0).is_some()
        || frame::stats().free_bytes <= free_before
    {
        fail(step.saturating_add(21));
    }
    drop(destroyer);
    drop(worker);
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(target);
    kprintln!("km01-a05: shared-backing-shrink ok");
}

fn run_shared_waiter_processing(
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let target = match process::new_empty_process() {
        Ok(process) => process,
        Err(_) => fail(step),
    };
    let head1 = phase_address(phase);
    let head2 = phase_address(phase.saturating_add(1));
    let wait_va = phase_address(phase.saturating_add(2));
    let object1 = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let object2 = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(2)),
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(3));
        };
        if space
            .map_memobj(head1, PAGE, 0, rw, rw, object1.clone(), true, None)
            .is_err()
            || space
                .map_memobj(head2, PAGE, 0, rw, rw, object2.clone(), true, None)
                .is_err()
        {
            fail(step.saturating_add(4));
        }
        write_robust_head(space, head1, step.saturating_add(5));
        write_robust_head(space, head2, step.saturating_add(6));
    }
    if robust::register_for_selftest(target.id, 20_001, head1, ROBUST_HEAD_SIZE).is_err()
        || robust::register_for_selftest(target.id, 20_002, head2, ROBUST_HEAD_SIZE).is_err()
    {
        fail(step.saturating_add(7));
    }
    let main = kernel_process();
    {
        let mut guard = main.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(8));
        };
        if space
            .map_memobj(wait_va, PAGE, 0, rw, rw, object1.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(9));
        }
    }
    let mut waiter_space = new_space(step.saturating_add(10));
    if waiter_space
        .map_memobj(wait_va, PAGE, 0, rw, rw, object1.clone(), true, None)
        .is_err()
    {
        fail(step.saturating_add(11));
    }
    let waiter_root = waiter_space.root().0;
    let waiter_incarnation = waiter_space.root_incarnation();
    let expected1 = word_after_owner_died(head1);
    let expected2 = word_after_owner_died(head2);
    WAIT_ADDRESS.store(wait_va.saturating_add(16), Ordering::Release);
    WAIT_EXPECTED.store(head1 as u32, Ordering::Release);
    WAITER_READY.store(false, Ordering::Release);
    WAITER_DONE.store(false, Ordering::Release);
    WAITER_STATUS.store(i32::MIN, Ordering::Release);
    let waiter = match super::selftest_roots::spawn_on_root(
        2,
        "km01-a05-waiter",
        waiter_entry,
        waiter_root,
        waiter_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(12)),
    };
    wait_until(step.saturating_add(13), || {
        WAITER_READY.load(Ordering::Acquire)
            && waiter.state() == ThreadState::Blocked
            && crate::syscall::futex::waiters_len() != 0
    });
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(14));
    *DESTROY_TARGET.lock() = Some(Arc::clone(&target));
    let destroyer = start_destroyer(step.saturating_add(15));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_target,
        step.saturating_add(16),
    );
    wait_until(step.saturating_add(17), temporary_root_pause_reached);
    if !hardware_matches(target_root)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
        || WAITER_DONE.load(Ordering::Acquire)
    {
        fail(step.saturating_add(18));
    }
    let free_before = frame::stats().free_bytes;
    let space = target.address_space.lock().take();
    let Some(space) = space else {
        fail(step.saturating_add(19));
    };
    queue_space_destruction(space, step.saturating_add(20));
    wait_destroyer_started(step.saturating_add(21));
    wait_until(step.saturating_add(22), || {
        ROOT_LIFECYCLE.is_retiring(target_incarnation)
    });
    if frame::stats().free_bytes != free_before || WAITER_DONE.load(Ordering::Acquire) {
        fail(step.saturating_add(23));
    }
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_worker_done(&worker, step.saturating_add(24));
    wait_destroyer_done(&destroyer, step.saturating_add(25));
    wait_until(step.saturating_add(26), || {
        WAITER_DONE.load(Ordering::Acquire) && waiter.state() == ThreadState::Dead
    });
    if WAITER_STATUS.load(Ordering::Acquire) != 0 {
        fail(step.saturating_add(27));
    }
    let Some(physical1) = object1.frame_at(0) else {
        fail(step.saturating_add(28));
    };
    let Some(physical2) = object2.frame_at(0) else {
        fail(step.saturating_add(29));
    };
    if physical_u32(frame::PhysAddr(physical1), 16, step.saturating_add(30)) != expected1
        || physical_u32(frame::PhysAddr(physical2), 16, step.saturating_add(31)) != expected2
        || ROOT_LIFECYCLE.validate_binding(target_root, target_incarnation)
        || ROOT_LIFECYCLE.is_retiring(target_incarnation)
        || ROOT_LIFECYCLE.has_borrows(target_incarnation)
        || frame::stats().free_bytes <= free_before
    {
        fail(step.saturating_add(32));
    }
    drop(destroyer);
    drop(worker);
    drop(waiter);
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(target);
    drop(waiter_space);
    kprintln!("km01-a05: shared-waiter-processing ok");
}

fn run_restore_recovery(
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
    let physical = translate_process(target, head, step.saturating_add(2));
    let expected = word_after_owner_died(head);
    uspace::arm_restore_failure();
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_kernel,
        step.saturating_add(3),
    );
    wait_worker_done(&worker, step.saturating_add(4));
    drop(worker);
    if physical_u32(frame::PhysAddr(physical.0), 16, step.saturating_add(5)) != expected
        || !ROOT_LIFECYCLE.validate_active_binding(target_root, target_incarnation)
        || !ROOT_LIFECYCLE.validate_active_binding(saved_root, saved_incarnation)
    {
        fail(step.saturating_add(6));
    }
    check_borrows(
        target_incarnation,
        saved_incarnation,
        0,
        step.saturating_add(7),
    );
    kprintln!("km01-a05: restore-recovery ok");
}

fn active_release_cycle(object: &MemShared<MemObject>, step: u32) {
    let mut space = new_space(step);
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let rw = (prot::READ | prot::WRITE) as u8;
    let base = HEAD_BASE.saturating_add(0x2000_0000);
    let mut index = 0u64;
    while index < 16 {
        let address = base.saturating_add(index.saturating_mul(PAGE));
        if space
            .map_memobj(address, PAGE, 0, rw, rw, object.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(1));
        }
        index = index.saturating_add(1);
    }
    let _critical = crate::sync::critical();
    // SAFETY: this is a freshly created live root with the shared kernel half mapped; the
    // monitor switches to it under the scheduler critical section and immediately releases it
    // through the production active-release interface, which restores the kernel root.
    if !unsafe { uspace::activate_user_root(root, incarnation, 0) } {
        fail(step.saturating_add(2));
    }
    space.release();
    if ROOT_LIFECYCLE.validate_binding(root, incarnation)
        || ROOT_LIFECYCLE.is_retiring(incarnation)
        || frame::is_table_frame(frame::PhysAddr(root))
    {
        fail(step.saturating_add(3));
    }
}

fn run_active_release(saved_root: u64, saved_incarnation: RootIncarnation, phase: u64, step: u32) {
    let mut space = new_space(step);
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let head = phase_address(phase);
    if space
        .map_anonymous(head, PAGE, (prot::READ | prot::WRITE) as u8)
        .is_err()
    {
        fail(step.saturating_add(1));
    }
    BORROW_ROOT.store(root, Ordering::Release);
    BORROW_INCARNATION.store(incarnation.raw(), Ordering::Release);
    BORROWER_DONE.store(false, Ordering::Release);
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let borrower = spawn_worker_cpu(
        1,
        saved_root,
        saved_incarnation,
        borrower_entry,
        step.saturating_add(2),
    );
    wait_until(step.saturating_add(3), temporary_root_pause_reached);
    if ROOT_LIFECYCLE.borrow_count(incarnation) != 1
        || ROOT_LIFECYCLE.current_root(1) != root
        || ROOT_LIFECYCLE.current_incarnation(1) != incarnation
    {
        fail(step.saturating_add(4));
    }
    ACTIVE_RELEASE_STARTED.store(false, Ordering::Release);
    ACTIVE_RELEASE_DONE.store(false, Ordering::Release);
    {
        let mut slot = ACTIVE_RELEASE_SPACE.lock();
        if slot.is_some() {
            fail(step.saturating_add(5));
        }
        *slot = Some(space);
    }
    let releaser = match super::selftest_roots::spawn_on_root(
        2,
        "km01-a05-active-release",
        active_release_entry,
        root,
        incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(6)),
    };
    wait_until(step.saturating_add(7), || {
        ACTIVE_RELEASE_STARTED.load(Ordering::Acquire)
    });
    let free_before = frame::stats().free_bytes;
    sleep::sleep_ns(20_000_000);
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_until(step.saturating_add(8), || {
        BORROWER_DONE.load(Ordering::Acquire) && borrower.state() == ThreadState::Dead
    });
    wait_until(step.saturating_add(9), || {
        ACTIVE_RELEASE_DONE.load(Ordering::Acquire) && releaser.state() == ThreadState::Dead
    });
    if ROOT_LIFECYCLE.validate_binding(root, incarnation)
        || ROOT_LIFECYCLE.is_retiring(incarnation)
        || ROOT_LIFECYCLE.borrow_count(incarnation) != 0
        || frame::is_table_frame(frame::PhysAddr(root))
        || frame::stats().free_bytes <= free_before
    {
        fail(step.saturating_add(10));
    }
    drop(borrower);
    drop(releaser);

    let object = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(11)),
    };
    active_release_cycle(&object, step.saturating_add(12));
    let baseline = crate::memory::heap::stats().0;
    let mut cycle = 0u32;
    while cycle < 4 {
        active_release_cycle(&object, step.saturating_add(13).saturating_add(cycle));
        cycle = cycle.saturating_add(1);
    }
    let after = crate::memory::heap::stats().0;
    if after > baseline.saturating_add(1024) {
        fail(step.saturating_add(20));
    }
    kprintln!("km01-a05: active-release ok");
}

fn run_writer_first_shrink(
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
    let object = match MemObject::new_paged(1, &kernel_process()) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let fill = match FillFrame::new() {
        Ok(fill) => fill,
        Err(_) => fail(step.saturating_add(2)),
    };
    if object.supply_frame(0, fill, None).is_err() {
        fail(step.saturating_add(3));
    }
    let Some(physical) = object.frame_at(0) else {
        fail(step.saturating_add(4));
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(5));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(6));
        }
        write_robust_head(space, head, step.saturating_add(7));
    }
    uspace::note_mem_alias(target.id, object.id(), head, PAGE);
    register_entry(&target, head, step.saturating_add(8));
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(9));
    *DESTROY_TARGET.lock() = Some(Arc::clone(&target));
    *REVOKE_OBJECT.lock() = Some(object.clone());
    REVOKE_DONE.store(false, Ordering::Release);
    REVOKE_STATUS.store(i32::MIN, Ordering::Release);
    uspace::arm_revoke_pause();
    let writer = match sched::spawn_kernel_on(2, "km01-a05-revoke", revoke_writer_entry) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(10)),
    };
    wait_until(step.saturating_add(11), uspace::revoke_pause_reached);
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_target,
        step.saturating_add(12),
    );
    wait_until(step.saturating_add(13), || {
        WORKER_STARTED.load(Ordering::Acquire)
    });
    sleep::sleep_ns(50_000_000);
    if ROOT_LIFECYCLE.borrow_count(target_incarnation) != 0 || temporary_root_pause_reached() {
        fail(step.saturating_add(14));
    }
    disarm_temporary_root_pause();
    uspace::release_revoke_pause();
    wait_until(step.saturating_add(15), || {
        REVOKE_DONE.load(Ordering::Acquire) && writer.state() == ThreadState::Dead
    });
    wait_until(step.saturating_add(16), || {
        WORKER_DONE.load(Ordering::Acquire) && worker.state() == ThreadState::Dead
    });
    if REVOKE_STATUS.load(Ordering::Acquire) != 0
        || object.frame_at(0).is_some()
        || object.has_borrowed_mapping()
        || !ROOT_LIFECYCLE.validate_active_binding(target_root, target_incarnation)
    {
        fail(step.saturating_add(17));
    }
    uspace::disarm_revoke_pause();
    *REVOKE_OBJECT.lock() = None;
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(writer);
    drop(worker);
    drop(target);
    let _ = physical;
    kprintln!("km01-a05: writer-first-shrink ok");
}

fn run_same_va_replacement(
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
    let wait_va = phase_address(phase.saturating_add(2));
    let object_a = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let object_b = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(2)),
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(3));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object_a.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(4));
        }
        write_robust_head(space, head, step.saturating_add(5));
    }
    register_entry(&target, head, step.saturating_add(6));
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(7));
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
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
    {
        fail(step.saturating_add(10));
    }
    let old = {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(11));
        };
        match space.unmap(head, PAGE) {
            Ok(deferred) => deferred,
            Err(_) => fail(step.saturating_add(12)),
        }
    };
    if !old.finish() {
        fail(step.saturating_add(13));
    }
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(14));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object_b.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(15));
        }
        write_robust_head(space, head, step.saturating_add(16));
    }
    let main = kernel_process();
    {
        let mut guard = main.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(17));
        };
        if space
            .map_memobj(wait_va, PAGE, 0, rw, rw, object_b.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(18));
        }
    }
    let mut waiter_space = new_space(step.saturating_add(19));
    if waiter_space
        .map_memobj(wait_va, PAGE, 0, rw, rw, object_b.clone(), true, None)
        .is_err()
    {
        fail(step.saturating_add(20));
    }
    let waiter_root = waiter_space.root().0;
    let waiter_incarnation = waiter_space.root_incarnation();
    WAIT_ADDRESS.store(wait_va.saturating_add(16), Ordering::Release);
    WAIT_EXPECTED.store(head as u32, Ordering::Release);
    WAITER_READY.store(false, Ordering::Release);
    WAITER_DONE.store(false, Ordering::Release);
    WAITER_STATUS.store(i32::MIN, Ordering::Release);
    let waiter = match super::selftest_roots::spawn_on_root(
        2,
        "km01-a05-waiter",
        waiter_entry,
        waiter_root,
        waiter_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(21)),
    };
    wait_until(step.saturating_add(22), || {
        WAITER_READY.load(Ordering::Acquire)
            && waiter.state() == ThreadState::Blocked
            && crate::syscall::futex::waiters_len() != 0
    });
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_worker_done(&worker, step.saturating_add(23));
    wait_until(step.saturating_add(24), || {
        WAITER_DONE.load(Ordering::Acquire) && waiter.state() == ThreadState::Dead
    });
    let Some(physical_a) = object_a.frame_at(0) else {
        fail(step.saturating_add(25));
    };
    let Some(physical_b) = object_b.frame_at(0) else {
        fail(step.saturating_add(26));
    };
    if WAITER_STATUS.load(Ordering::Acquire) != 0
        || physical_u32(frame::PhysAddr(physical_a), 16, step.saturating_add(27)) != head as u32
        || physical_u32(frame::PhysAddr(physical_b), 16, step.saturating_add(28))
            != word_after_owner_died(head)
        || object_a.has_borrowed_mapping()
        || object_b.has_borrowed_mapping()
    {
        fail(step.saturating_add(29));
    }
    drop(waiter);
    drop(worker);
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(target);
    drop(waiter_space);
    kprintln!("km01-a05: same-va-replacement ok");
}

fn run_replacement_detachment(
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
    let wait_va = phase_address(phase.saturating_add(2));
    let object_a = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let object_b = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(2)),
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(3));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object_a.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(4));
        }
        write_robust_head(space, head, step.saturating_add(5));
    }
    register_entry(&target, head, step.saturating_add(6));
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(7));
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
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
    {
        fail(step.saturating_add(10));
    }
    let old = {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(11));
        };
        match space.unmap(head, PAGE) {
            Ok(deferred) => deferred,
            Err(_) => fail(step.saturating_add(12)),
        }
    };
    if !old.finish() {
        fail(step.saturating_add(13));
    }
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(14));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object_b.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(15));
        }
        write_robust_head(space, head, step.saturating_add(16));
    }
    let main = kernel_process();
    {
        let mut guard = main.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(35));
        };
        if space
            .map_memobj(wait_va, PAGE, 0, rw, rw, object_b.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(36));
        }
    }
    let mut waiter_space = new_space(step.saturating_add(17));
    if waiter_space
        .map_memobj(wait_va, PAGE, 0, rw, rw, object_b.clone(), true, None)
        .is_err()
    {
        fail(step.saturating_add(18));
    }
    let waiter_root = waiter_space.root().0;
    let waiter_incarnation = waiter_space.root_incarnation();
    WAIT_ADDRESS.store(wait_va.saturating_add(16), Ordering::Release);
    WAIT_EXPECTED.store(head as u32, Ordering::Release);
    WAITER_READY.store(false, Ordering::Release);
    WAITER_DONE.store(false, Ordering::Release);
    WAITER_STATUS.store(i32::MIN, Ordering::Release);
    let waiter = match super::selftest_roots::spawn_on_root(
        2,
        "km01-a05-detach-waiter",
        waiter_entry,
        waiter_root,
        waiter_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(19)),
    };
    wait_until(step.saturating_add(20), || {
        WAITER_READY.load(Ordering::Acquire)
            && waiter.state() == ThreadState::Blocked
            && crate::syscall::futex::waiters_len() != 0
    });
    let free_before = frame::stats().free_bytes;
    let space = target.address_space.lock().take();
    let Some(space) = space else {
        fail(step.saturating_add(21));
    };
    let destroyer = start_destroyer(step.saturating_add(34));
    queue_space_destruction(space, step.saturating_add(22));
    wait_destroyer_started(step.saturating_add(23));
    wait_until(step.saturating_add(24), || {
        ROOT_LIFECYCLE.is_retiring(target_incarnation)
    });
    if ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
        || frame::stats().free_bytes != free_before
        || WAITER_DONE.load(Ordering::Acquire)
    {
        fail(step.saturating_add(25));
    }
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_worker_done(&worker, step.saturating_add(26));
    wait_destroyer_done(&destroyer, step.saturating_add(27));
    wait_until(step.saturating_add(28), || {
        WAITER_DONE.load(Ordering::Acquire) && waiter.state() == ThreadState::Dead
    });
    let Some(physical_a) = object_a.frame_at(0) else {
        fail(step.saturating_add(29));
    };
    let Some(physical_b) = object_b.frame_at(0) else {
        fail(step.saturating_add(30));
    };
    if WAITER_STATUS.load(Ordering::Acquire) != 0
        || physical_u32(frame::PhysAddr(physical_a), 16, step.saturating_add(31)) != head as u32
        || physical_u32(frame::PhysAddr(physical_b), 16, step.saturating_add(32))
            != word_after_owner_died(head)
        || object_a.has_borrowed_mapping()
        || object_b.has_borrowed_mapping()
        || ROOT_LIFECYCLE.validate_binding(target_root, target_incarnation)
        || ROOT_LIFECYCLE.is_retiring(target_incarnation)
        || ROOT_LIFECYCLE.has_borrows(target_incarnation)
        || frame::stats().free_bytes <= free_before
    {
        fail(step.saturating_add(33));
    }
    drop(destroyer);
    drop(worker);
    drop(waiter);
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(target);
    drop(waiter_space);
    kprintln!("km01-a05: replacement-detachment ok");
}

fn run_word_boundary_replacement(
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    const A_WORD: u32 = 0x8000_0011;
    const B_WORD: u32 = 0x0000_0022;
    let target = match process::new_empty_process() {
        Ok(process) => process,
        Err(_) => fail(step),
    };
    let head = phase_address(phase);
    let wait_va = phase_address(phase.saturating_add(2));
    let object_a = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let object_b = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(2)),
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(3));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object_a.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(4));
        }
        write_robust_head_with_word(space, head, A_WORD, step.saturating_add(5));
    }
    register_entry(&target, head, step.saturating_add(6));
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(7));
    *DESTROY_TARGET.lock() = Some(Arc::clone(&target));
    let main = kernel_process();
    {
        let mut guard = main.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(28));
        };
        if space
            .map_memobj(wait_va, PAGE, 0, rw, rw, object_b.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(29));
        }
    }
    let mut waiter_space = new_space(step.saturating_add(8));
    if waiter_space
        .map_memobj(wait_va, PAGE, 0, rw, rw, object_b.clone(), true, None)
        .is_err()
        || waiter_space
            .write_user(wait_va.saturating_add(32), &B_WORD.to_le_bytes())
            .is_err()
    {
        fail(step.saturating_add(9));
    }
    let waiter_root = waiter_space.root().0;
    let waiter_incarnation = waiter_space.root_incarnation();
    WAIT_ADDRESS.store(wait_va.saturating_add(32), Ordering::Release);
    WAIT_EXPECTED.store(B_WORD, Ordering::Release);
    WAITER_READY.store(false, Ordering::Release);
    WAITER_DONE.store(false, Ordering::Release);
    WAITER_STATUS.store(i32::MIN, Ordering::Release);
    let waiter = match super::selftest_roots::spawn_on_root(
        2,
        "km01-a05-boundary-waiter",
        waiter_entry,
        waiter_root,
        waiter_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(10)),
    };
    wait_until(step.saturating_add(11), || {
        WAITER_READY.load(Ordering::Acquire)
            && waiter.state() == ThreadState::Blocked
            && crate::syscall::futex::waiters_len() != 0
    });
    robust::arm_word_access_pause();
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_target,
        step.saturating_add(12),
    );
    wait_until(step.saturating_add(13), robust::word_access_pause_reached);
    if ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
    {
        fail(step.saturating_add(14));
    }
    let old = {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(15));
        };
        match space.unmap(head, PAGE) {
            Ok(deferred) => deferred,
            Err(_) => fail(step.saturating_add(16)),
        }
    };
    if !old.finish() {
        fail(step.saturating_add(17));
    }
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(18));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object_b.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(19));
        }
        write_robust_head_with_word(space, head, B_WORD, step.saturating_add(20));
    }
    robust::release_word_access_pause();
    robust::disarm_word_access_pause();
    wait_worker_done(&worker, step.saturating_add(21));
    wait_until(step.saturating_add(22), || {
        WAITER_DONE.load(Ordering::Acquire) && waiter.state() == ThreadState::Dead
    });
    let Some(physical_a) = object_a.frame_at(0) else {
        fail(step.saturating_add(23));
    };
    let Some(physical_b) = object_b.frame_at(0) else {
        fail(step.saturating_add(24));
    };
    if WAITER_STATUS.load(Ordering::Acquire) != 0
        || physical_u32(frame::PhysAddr(physical_a), 32, step.saturating_add(25)) != A_WORD
        || physical_u32(frame::PhysAddr(physical_b), 32, step.saturating_add(26))
            != word_after_owner_died(u64::from(B_WORD))
        || object_a.has_borrowed_mapping()
        || object_b.has_borrowed_mapping()
    {
        fail(step.saturating_add(27));
    }
    robust::disarm_word_access_pause();
    drop(waiter);
    drop(worker);
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(target);
    drop(waiter_space);
    kprintln!("km01-a05: word-boundary-replacement ok");
}

fn run_drop_saturation(phase: u64, step: u32) {
    let mut space = new_space(step);
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let first_va = phase_address(phase);
    let second_va = phase_address(phase.saturating_add(1));
    let object1 = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let object2 = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(2)),
    };
    let Some(physical1) = object1.frame_at(0) else {
        fail(step.saturating_add(3));
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    if space
        .map_memobj(first_va, PAGE, 0, rw, rw, object1.clone(), true, None)
        .is_err()
        || space
            .map_memobj(second_va, PAGE, 0, rw, rw, object2.clone(), true, None)
            .is_err()
    {
        fail(step.saturating_add(4));
    }
    object1.borrowed_mapping_pin().set_count_for_selftest(1);
    object2
        .borrowed_mapping_pin()
        .set_count_for_selftest(u32::MAX);
    let weak1 = MemShared::downgrade(&object1);
    drop(object1);
    let spaces_before = uspace::quarantined_spaces();
    let free_before = frame::stats().free_bytes;
    drop(space);
    let mut first_survived = false;
    if let Some(object) = weak1.upgrade() {
        first_survived = object.borrowed_mapping_pin().count_for_selftest() == 1
            && object.frame_at(0) == Some(physical1);
    }
    if !ROOT_LIFECYCLE.is_retiring(incarnation)
        || ROOT_LIFECYCLE.validate_active_binding(root, incarnation)
        || !ROOT_LIFECYCLE.validate_binding(root, incarnation)
        || frame::stats().free_bytes != free_before
        || !first_survived
        || object2.borrowed_mapping_pin().count_for_selftest() != u32::MAX
        || uspace::quarantined_spaces() != spaces_before.saturating_add(1)
    {
        fail(step.saturating_add(5));
    }
    object2.borrowed_mapping_pin().set_count_for_selftest(1);
    if !uspace::retry_quarantined_destruction(incarnation) {
        fail(step.saturating_add(6));
    }
    if uspace::quarantined_spaces() != spaces_before
        || ROOT_LIFECYCLE.validate_binding(root, incarnation)
        || ROOT_LIFECYCLE.is_retiring(incarnation)
        || frame::is_table_frame(frame::PhysAddr(root))
        || frame::stats().free_bytes <= free_before
        || weak1.upgrade().is_some()
        || object2.borrowed_mapping_pin().count_for_selftest() != 1
        || !object2.has_borrowed_mapping()
        || uspace::retry_quarantined_destruction(incarnation)
    {
        fail(step.saturating_add(7));
    }
    object2.remove_borrowed_mapping();
    if object2.has_borrowed_mapping() || object2.borrowed_mapping_pin().count_for_selftest() != 0 {
        fail(step.saturating_add(8));
    }
    kprintln!("km01-a05: drop-saturation ok");
}

fn run_publication_race(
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
    let wait_va = phase_address(phase.saturating_add(2));
    let object_a = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let object_b = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(2)),
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(3));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object_a.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(4));
        }
        write_robust_head(space, head, step.saturating_add(5));
    }
    register_entry(&target, head, step.saturating_add(6));
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(7));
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
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
    {
        fail(step.saturating_add(10));
    }
    let old = {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(11));
        };
        match space.unmap(head, PAGE) {
            Ok(deferred) => deferred,
            Err(_) => fail(step.saturating_add(12)),
        }
    };
    if !old.finish() {
        fail(step.saturating_add(13));
    }
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(14));
        };
        if space
            .map_memobj(head, PAGE, 0, rw, rw, object_b.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(15));
        }
        write_robust_head(space, head, step.saturating_add(16));
    }
    let main = kernel_process();
    {
        let mut guard = main.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(17));
        };
        if space
            .map_memobj(wait_va, PAGE, 0, rw, rw, object_b.clone(), true, None)
            .is_err()
        {
            fail(step.saturating_add(18));
        }
    }
    let mut waiter_space = new_space(step.saturating_add(19));
    if waiter_space
        .map_memobj(wait_va, PAGE, 0, rw, rw, object_b.clone(), true, None)
        .is_err()
    {
        fail(step.saturating_add(20));
    }
    let waiter_root = waiter_space.root().0;
    let waiter_incarnation = waiter_space.root_incarnation();
    WAIT_ADDRESS.store(wait_va.saturating_add(16), Ordering::Release);
    WAIT_EXPECTED.store(head as u32, Ordering::Release);
    WAITER_READY.store(false, Ordering::Release);
    WAITER_DONE.store(false, Ordering::Release);
    WAITER_STATUS.store(i32::MIN, Ordering::Release);
    let waiter = match super::selftest_roots::spawn_on_root(
        2,
        "km01-a05-publish-waiter",
        waiter_entry,
        waiter_root,
        waiter_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(21)),
    };
    wait_until(step.saturating_add(22), || {
        WAITER_READY.load(Ordering::Acquire)
            && waiter.state() == ThreadState::Blocked
            && crate::syscall::futex::waiters_len() != 0
    });
    let free_before = frame::stats().free_bytes;
    let space = target.address_space.lock().take();
    let Some(space) = space else {
        fail(step.saturating_add(23));
    };
    robust::arm_bind_miss_pause();
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_until(step.saturating_add(24), robust::bind_miss_pause_reached);
    if ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1 || WAITER_DONE.load(Ordering::Acquire) {
        fail(step.saturating_add(25));
    }
    let destroyer = start_destroyer(step.saturating_add(26));
    queue_space_destruction(space, step.saturating_add(27));
    wait_destroyer_started(step.saturating_add(28));
    wait_until(step.saturating_add(29), || {
        ROOT_LIFECYCLE.is_retiring(target_incarnation)
    });
    if frame::stats().free_bytes != free_before || WAITER_DONE.load(Ordering::Acquire) {
        fail(step.saturating_add(30));
    }
    robust::release_bind_miss_pause();
    robust::disarm_bind_miss_pause();
    wait_worker_done(&worker, step.saturating_add(31));
    wait_destroyer_done(&destroyer, step.saturating_add(32));
    wait_until(step.saturating_add(33), || {
        WAITER_DONE.load(Ordering::Acquire) && waiter.state() == ThreadState::Dead
    });
    let Some(physical_a) = object_a.frame_at(0) else {
        fail(step.saturating_add(34));
    };
    let Some(physical_b) = object_b.frame_at(0) else {
        fail(step.saturating_add(35));
    };
    if WAITER_STATUS.load(Ordering::Acquire) != 0
        || physical_u32(frame::PhysAddr(physical_a), 16, step.saturating_add(36)) != head as u32
        || physical_u32(frame::PhysAddr(physical_b), 16, step.saturating_add(37))
            != word_after_owner_died(head)
        || object_a.has_borrowed_mapping()
        || object_b.has_borrowed_mapping()
        || ROOT_LIFECYCLE.validate_binding(target_root, target_incarnation)
        || ROOT_LIFECYCLE.is_retiring(target_incarnation)
        || frame::stats().free_bytes <= free_before
    {
        fail(step.saturating_add(38));
    }
    robust::disarm_bind_miss_pause();
    drop(destroyer);
    drop(worker);
    drop(waiter);
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(target);
    drop(waiter_space);
    kprintln!("km01-a05: publication-race ok");
}

fn run_quarantine_backing_lifetime(
    saved_root: u64,
    saved_incarnation: RootIncarnation,
    phase: u64,
    step: u32,
) {
    let target = match process::new_empty_process() {
        Ok(process) => process,
        Err(_) => fail(step),
    };
    let sparse_va = phase_address(phase);
    let saturated_va = phase_address(phase.saturating_add(1));
    let rw = (prot::READ | prot::WRITE) as u8;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(1));
        };
        if space.map_anonymous(sparse_va, PAGE, rw).is_err() {
            fail(step.saturating_add(2));
        }
    }
    register_entry(&target, sparse_va, step.saturating_add(3));
    let (target_root, target_incarnation) = target_binding(&target, step.saturating_add(4));
    *DESTROY_TARGET.lock() = Some(Arc::clone(&target));
    arm_temporary_root_pause(1, TemporaryRootStage::AfterActivation);
    let worker = spawn_worker(
        saved_root,
        saved_incarnation,
        worker_walk_target,
        step.saturating_add(5),
    );
    wait_until(step.saturating_add(6), temporary_root_pause_reached);
    if !hardware_matches(target_root)
        || ROOT_LIFECYCLE.current_root(1) != target_root
        || ROOT_LIFECYCLE.current_incarnation(1) != target_incarnation
        || ROOT_LIFECYCLE.borrow_count(target_incarnation) != 1
    {
        fail(step.saturating_add(7));
    }
    let old = {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(8));
        };
        match space.unmap(sparse_va, PAGE) {
            Ok(deferred) => deferred,
            Err(_) => fail(step.saturating_add(9)),
        }
    };
    if !old.finish() {
        fail(step.saturating_add(10));
    }
    let sparse = match MemObject::new_paged(1, &kernel_process()) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(11)),
    };
    let fill = match FillFrame::new() {
        Ok(fill) => fill,
        Err(_) => fail(step.saturating_add(12)),
    };
    if sparse.supply_frame(0, fill, None).is_err() {
        fail(step.saturating_add(13));
    }
    let Some(physical_sparse) = sparse.frame_at(0) else {
        fail(step.saturating_add(14));
    };
    let saturated = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(15)),
    };
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(step.saturating_add(16));
        };
        if space
            .map_memobj(sparse_va, PAGE, 0, rw, rw, sparse.clone(), true, None)
            .is_err()
            || space
                .map_memobj(saturated_va, PAGE, 0, rw, rw, saturated.clone(), true, None)
                .is_err()
        {
            fail(step.saturating_add(17));
        }
    }
    uspace::note_mem_alias(target.id, sparse.id(), sparse_va, PAGE);
    if sparse.borrowed_mapping_pin().count_for_selftest() != 0 {
        fail(step.saturating_add(18));
    }
    saturated
        .borrowed_mapping_pin()
        .set_count_for_selftest(u32::MAX);
    let spaces_before = uspace::quarantined_spaces();
    let free_before = frame::stats().free_bytes;
    let lifecycle = uspace::backing_lifecycle();
    let space = target.address_space.lock().take();
    let Some(space) = space else {
        fail(step.saturating_add(19));
    };
    drop(space);
    drop(lifecycle);
    if !ROOT_LIFECYCLE.is_retiring(target_incarnation)
        || !ROOT_LIFECYCLE.validate_binding(target_root, target_incarnation)
        || ROOT_LIFECYCLE.validate_active_binding(target_root, target_incarnation)
        || sparse.borrowed_mapping_pin().count_for_selftest() != 0
        || saturated.borrowed_mapping_pin().count_for_selftest() != u32::MAX
        || frame::stats().free_bytes != free_before
        || sparse.frame_at(0) != Some(physical_sparse)
        || uspace::quarantined_spaces() != spaces_before.saturating_add(1)
    {
        fail(step.saturating_add(20));
    }
    if uspace::revoke_backing_pages(&sparse, 0) != Err(Errno::EIO)
        || sparse.frame_at(0) != Some(physical_sparse)
        || frame::stats().free_bytes != free_before
    {
        fail(step.saturating_add(21));
    }
    saturated.borrowed_mapping_pin().set_count_for_selftest(0);
    uspace::arm_retry_transfer_pause();
    RETRY_STARTED.store(false, Ordering::Release);
    RETRY_DONE.store(false, Ordering::Release);
    RETRY_OK.store(false, Ordering::Release);
    RETRY_INCARNATION.store(target_incarnation.raw(), Ordering::Release);
    let retry_thread =
        match sched::spawn_kernel_on(2, "km01-a05-backing-retry", retry_quarantined_entry) {
            Ok(thread) => thread,
            Err(_) => fail(step.saturating_add(22)),
        };
    wait_until(
        step.saturating_add(23),
        uspace::retry_transfer_pause_reached,
    );
    if uspace::quarantined_spaces() != spaces_before
        || uspace::revoke_backing_pages(&sparse, 0) != Err(Errno::EIO)
        || sparse.frame_at(0) != Some(physical_sparse)
        || frame::stats().free_bytes != free_before
    {
        fail(step.saturating_add(24));
    }
    uspace::release_retry_transfer_pause();
    uspace::disarm_retry_transfer_pause();
    release_temporary_root_pause();
    disarm_temporary_root_pause();
    wait_worker_done(&worker, step.saturating_add(25));
    wait_until(step.saturating_add(26), || {
        RETRY_DONE.load(Ordering::Acquire) && retry_thread.state() == ThreadState::Dead
    });
    if !RETRY_OK.load(Ordering::Acquire)
        || uspace::quarantined_spaces() != spaces_before
        || ROOT_LIFECYCLE.validate_binding(target_root, target_incarnation)
        || ROOT_LIFECYCLE.is_retiring(target_incarnation)
        || frame::is_table_frame(frame::PhysAddr(target_root))
        || sparse.borrowed_mapping_pin().count_for_selftest() != 0
        || saturated.borrowed_mapping_pin().count_for_selftest() != 0
    {
        fail(step.saturating_add(27));
    }
    if uspace::revoke_backing_pages(&sparse, 0) != Ok(()) || sparse.frame_at(0).is_some() {
        fail(step.saturating_add(28));
    }
    uspace::disarm_retry_transfer_pause();
    uspace::forget_mem_aliases(target.id);
    *DESTROY_TARGET.lock() = None;
    process::unregister_pid(target.id);
    drop(retry_thread);
    drop(worker);
    drop(target);
    drop(saturated);
    drop(sparse);
    kprintln!("km01-a05: quarantine-backing ok");
}

fn run_quarantine_departure(phase: u64, step: u32) {
    let mut space = new_space(step);
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let first_va = phase_address(phase);
    let second_va = phase_address(phase.saturating_add(1));
    let object1 = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let object2 = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(2)),
    };
    let Some(physical1) = object1.frame_at(0) else {
        fail(step.saturating_add(3));
    };
    let rw = (prot::READ | prot::WRITE) as u8;
    if space
        .map_memobj(first_va, PAGE, 0, rw, rw, object1.clone(), true, None)
        .is_err()
        || space
            .map_memobj(second_va, PAGE, 0, rw, rw, object2.clone(), true, None)
            .is_err()
    {
        fail(step.saturating_add(4));
    }
    object2
        .borrowed_mapping_pin()
        .set_count_for_selftest(u32::MAX);
    let weak1 = MemShared::downgrade(&object1);
    drop(object1);
    let spaces_before = uspace::quarantined_spaces();
    let quarantine_roots_before = uspace::quarantined_roots();
    let free_before = frame::stats().free_bytes;
    DEPARTURE_ROOT.store(root, Ordering::Release);
    DEPARTURE_INCARNATION.store(incarnation.raw(), Ordering::Release);
    DEPARTURE_READY.store(false, Ordering::Release);
    DEPARTURE_DROP_GO.store(false, Ordering::Release);
    DEPARTURE_DROPPED.store(false, Ordering::Release);
    DEPARTURE_RELEASE.store(false, Ordering::Release);
    let worker = match super::selftest_roots::spawn_on_root(
        1,
        "km01-a05-departure",
        departure_borrower_entry,
        root,
        incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(5)),
    };
    wait_until(step.saturating_add(6), || {
        DEPARTURE_READY.load(Ordering::Acquire)
            && ROOT_LIFECYCLE.borrow_count(incarnation) == 1
            && ROOT_LIFECYCLE.current_root(1) == root
            && ROOT_LIFECYCLE.current_incarnation(1) == incarnation
    });
    drop(space);
    let mut survived_quarantine = false;
    if let Some(object) = weak1.upgrade() {
        survived_quarantine = object.frame_at(0) == Some(physical1);
    }
    if !ROOT_LIFECYCLE.is_retiring(incarnation)
        || ROOT_LIFECYCLE.validate_active_binding(root, incarnation)
        || frame::stats().free_bytes != free_before
        || !survived_quarantine
        || uspace::quarantined_spaces() != spaces_before.saturating_add(1)
    {
        fail(step.saturating_add(7));
    }
    DEPARTURE_DROP_GO.store(true, Ordering::Release);
    wait_until(step.saturating_add(8), || {
        DEPARTURE_DROPPED.load(Ordering::Acquire) && ROOT_LIFECYCLE.borrow_count(incarnation) == 0
    });
    if ROOT_LIFECYCLE.current_root(1) != root
        || ROOT_LIFECYCLE.current_incarnation(1) != incarnation
        || !ROOT_LIFECYCLE.is_retiring(incarnation)
        || frame::stats().free_bytes != free_before
    {
        fail(step.saturating_add(9));
    }
    object2.borrowed_mapping_pin().set_count_for_selftest(0);
    RETRY_STARTED.store(false, Ordering::Release);
    RETRY_DONE.store(false, Ordering::Release);
    RETRY_OK.store(false, Ordering::Release);
    RETRY_INCARNATION.store(incarnation.raw(), Ordering::Release);
    let retry_thread =
        match sched::spawn_kernel_on(2, "km01-a05-departure-retry", retry_quarantined_entry) {
            Ok(thread) => thread,
            Err(_) => fail(step.saturating_add(10)),
        };
    wait_until(step.saturating_add(11), || {
        RETRY_STARTED.load(Ordering::Acquire) && uspace::quarantined_spaces() == spaces_before
    });
    sleep::sleep_ns(20_000_000);
    let mut survived_retry_wait = false;
    if let Some(object) = weak1.upgrade() {
        survived_retry_wait = object.frame_at(0) == Some(physical1);
    }
    if RETRY_DONE.load(Ordering::Acquire)
        || frame::stats().free_bytes != free_before
        || !survived_retry_wait
        || ROOT_LIFECYCLE.current_root(1) != root
        || ROOT_LIFECYCLE.current_incarnation(1) != incarnation
        || !ROOT_LIFECYCLE.is_retiring(incarnation)
    {
        fail(step.saturating_add(12));
    }
    DEPARTURE_RELEASE.store(true, Ordering::Release);
    wait_until(step.saturating_add(13), || {
        worker.state() == ThreadState::Dead
            && RETRY_DONE.load(Ordering::Acquire)
            && retry_thread.state() == ThreadState::Dead
    });
    if !RETRY_OK.load(Ordering::Acquire)
        || ROOT_LIFECYCLE.validate_binding(root, incarnation)
        || ROOT_LIFECYCLE.is_retiring(incarnation)
        || frame::is_table_frame(frame::PhysAddr(root))
        || frame::stats().free_bytes <= free_before
        || weak1.upgrade().is_some()
        || object2.borrowed_mapping_pin().count_for_selftest() != 0
        || uspace::quarantined_spaces() != spaces_before
        || uspace::quarantined_roots() != quarantine_roots_before
    {
        fail(step.saturating_add(14));
    }
    drop(retry_thread);
    drop(worker);
    drop(object2);
    kprintln!("km01-a05: quarantine-departure ok");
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
    run_saved_root_destruction(&target, target_root, target_incarnation, 8, 170);
    run_shared_backing_shrink(saved_root, saved_incarnation, 9, 200);
    run_shared_waiter_processing(saved_root, saved_incarnation, 10, 230);
    run_restore_recovery(
        &target,
        target_root,
        target_incarnation,
        saved_root,
        saved_incarnation,
        13,
        270,
    );
    run_active_release(saved_root, saved_incarnation, 20, 340);
    run_writer_first_shrink(saved_root, saved_incarnation, 22, 380);
    run_same_va_replacement(saved_root, saved_incarnation, 24, 420);
    run_replacement_detachment(saved_root, saved_incarnation, 28, 470);
    run_word_boundary_replacement(saved_root, saved_incarnation, 32, 520);
    run_drop_saturation(36, 560);
    run_publication_race(saved_root, saved_incarnation, 40, 600);
    run_quarantine_backing_lifetime(saved_root, saved_incarnation, 44, 650);
    run_quarantine_departure(48, 700);
    #[cfg(target_arch = "x86_64")]
    run_reader_guard(
        &target,
        target_root,
        target_incarnation,
        saved_root,
        saved_incarnation,
        6,
        300,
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
