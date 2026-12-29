// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `selftest=km01-a03`: AArch64 root-incarnation, ASID-retirement and cached-intermediate
//! translation lifetime proof on live objects.
//!
//! The fixture drives the real AArch64 mapper, root lifetime table, ASID allocator and MMU
//! switch/retirement paths. It proves that destruction completes a broadcast all-ASID/global
//! invalidation under the ASID interlock before releasing any old table frame, that root-PA and
//! intermediate-table reuse before ASID exhaustion receive no stale translation context, that
//! PROT_NONE transitions are non-global, and that concurrent rollover/migration/empty-root
//! switching preserves ownership.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use raven_abi::types::prot;
use raven_rmm::{Aarch64Encoding, Encoding, PageFlags, PageTable, PhysAddr, VirtAddr};

use crate::arch::mmu;
use crate::boot;
use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::frame;
use crate::memory::paging;
use crate::memory::root_lifecycle::{ROOT_LIFECYCLE, RootIncarnation};
use crate::memory::uspace::UserAddressSpace;
use crate::sched;
use crate::sched::sleep;
use crate::sched::thread::{Thread, ThreadState};
use crate::time;

const PAGE: u64 = 4096;
const WAIT_NS: u64 = 10_000_000_000;
const MAX_RECYCLE_PROBES: usize = 512;
const MAX_RAW_FRAMES: usize = 512;

const OLD_VA_A: u64 = 0x0000_0000_4000_0000;
const OLD_VA_B: u64 = 0x0000_0000_8000_0000;
const OLD_VA_NONE: u64 = 0x0000_0000_C000_0000;
const NEW_VA_A: u64 = 0x0000_0001_4000_0000;
const NEW_VA_B: u64 = 0x0000_0001_C000_0000;
const NEW_VA_NONE: u64 = 0x0000_0002_4000_0000;
const STRESS_POOL: usize = 280;
const STRESS_POOL_BASE: u64 = 0x0000_0003_0000_0000;
const STRESS_LOOPS: u64 = 700;

static DESTROY_SPACE: spin::Mutex<Option<UserAddressSpace>> = spin::Mutex::new(None);
static DESTROY_READY: AtomicBool = AtomicBool::new(false);
static DESTROY_GO: AtomicU64 = AtomicU64::new(0);
static DESTROY_DONE: AtomicU64 = AtomicU64::new(0);
static DESTROY_STOP: AtomicBool = AtomicBool::new(false);

static TARGET_READY: AtomicBool = AtomicBool::new(false);
static TARGET_STOP: AtomicBool = AtomicBool::new(false);

static STRESS_START: AtomicBool = AtomicBool::new(false);
static STRESS_STOP: AtomicBool = AtomicBool::new(false);
static STRESS_DONE: AtomicU64 = AtomicU64::new(0);
static STRESS_SWITCHES: AtomicU64 = AtomicU64::new(0);
static STRESS_EMPTY_SWITCHES: AtomicU64 = AtomicU64::new(0);
static STRESS_SHARED_SWITCHES: AtomicU64 = AtomicU64::new(0);
static STRESS_SHARED_ROOT: AtomicU64 = AtomicU64::new(0);
static STRESS_SHARED_INCARNATION: AtomicU64 = AtomicU64::new(0);
static STRESS_TOKENS: [AtomicU64; STRESS_POOL] = [const { AtomicU64::new(0) }; STRESS_POOL];

fn fail(step: u32) -> ! {
    kprintln!("km01-a03: failed step={step}");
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

fn map_anonymous(space: &mut UserAddressSpace, address: u64, protection: u8, step: u32) {
    if space.map_anonymous(address, PAGE, protection).is_err() {
        fail(step);
    }
}

fn translate_flags(space: &mut UserAddressSpace, address: u64, step: u32) -> PageFlags {
    let Some(virt) = VirtAddr::new(address) else {
        fail(step);
    };
    let mut mapper = match space.mapper() {
        Ok(mapper) => mapper,
        Err(_) => fail(step.saturating_add(1)),
    };
    match mapper.translate(virt) {
        Some((_physical, flags, _size)) => flags,
        None => fail(step.saturating_add(2)),
    }
}

fn translate_present(space: &mut UserAddressSpace, address: u64) -> bool {
    let Some(virt) = VirtAddr::new(address) else {
        return false;
    };
    let Ok(mut mapper) = space.mapper() else {
        return false;
    };
    mapper.translate(virt).is_some()
}

fn record_table_path(root: u64, address: u64, tables: &mut Vec<u64>, step: u32) {
    let Some(virt) = VirtAddr::new(address) else {
        fail(step);
    };
    let memory = paging::KernelPhysMemory;
    let mut table = PageTable::new(PhysAddr(root), (Aarch64Encoding::PAGE_LEVELS - 1) as u8);
    loop {
        let index = table.index_of(virt);
        let Some(entry) = table.entry_acquire(&memory, index) else {
            fail(step.saturating_add(1));
        };
        if !Aarch64Encoding::is_present(entry.raw()) {
            fail(step.saturating_add(2));
        }
        if table.level() == 0 {
            return;
        }
        if !Aarch64Encoding::is_table(entry.raw(), table.level()) {
            fail(step.saturating_add(3));
        }
        let child = entry.address();
        if child.0 != (root & !(PAGE - 1)) && !tables.contains(&child.0) {
            tables.push(child.0);
        }
        table = PageTable::new(child, table.level().saturating_sub(1));
    }
}

fn prot_none_transition(space: &mut UserAddressSpace, address: u64, step: u32) {
    map_anonymous(space, address, (prot::READ | prot::WRITE) as u8, step);
    let deferred = match space.protect(address, PAGE, 0) {
        Ok(deferred) => deferred,
        Err(_) => fail(step.saturating_add(1)),
    };
    if deferred.finish().is_err() {
        fail(step.saturating_add(2));
    }
    let flags = translate_flags(space, address, step.saturating_add(3));
    if !flags.is_present() || flags.is_user() || flags.is_global() {
        fail(step.saturating_add(4));
    }
    let rw = (prot::READ | prot::WRITE) as u8;
    let deferred = match space.protect(address, PAGE, rw) {
        Ok(deferred) => deferred,
        Err(_) => fail(step.saturating_add(5)),
    };
    if deferred.finish().is_err() {
        fail(step.saturating_add(6));
    }
    let flags = translate_flags(space, address, step.saturating_add(7));
    if !flags.is_present() || !flags.is_user() || !flags.is_writable() || flags.is_global() {
        fail(step.saturating_add(8));
    }
}

fn target_entry() {
    TARGET_READY.store(true, Ordering::Release);
    while !TARGET_STOP.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    sched::exit_thread(0);
}

fn spawn_target(cpu: usize, root: u64, incarnation: RootIncarnation, step: u32) -> Arc<Thread> {
    TARGET_READY.store(false, Ordering::Release);
    TARGET_STOP.store(false, Ordering::Release);
    match sched::spawn_kernel_on_root(cpu, "km01-a03-target", target_entry, root, incarnation) {
        Ok(thread) => thread,
        Err(_) => fail(step),
    }
}

fn wait_target(cpu: usize, root: u64, incarnation: RootIncarnation, step: u32) {
    wait_until(step, || {
        TARGET_READY.load(Ordering::Acquire)
            && ROOT_LIFECYCLE.current_root(cpu) == root
            && ROOT_LIFECYCLE.current_incarnation(cpu) == incarnation
    });
}

fn stop_target(cpu: usize, thread: &Arc<Thread>, step: u32) {
    TARGET_STOP.store(true, Ordering::Release);
    let Some(kernel_root) = sched::kernel_cr3() else {
        fail(step);
    };
    let Some(kernel_incarnation) = sched::kernel_root_incarnation() else {
        fail(step.saturating_add(1));
    };
    wait_until(step.saturating_add(2), || {
        thread.state() == ThreadState::Dead
            && sched::holder_state(thread.id)[0] == 0
            && ROOT_LIFECYCLE.current_root(cpu) == kernel_root
            && ROOT_LIFECYCLE.current_incarnation(cpu) == kernel_incarnation
            && !ROOT_LIFECYCLE.switch_in_progress_references(kernel_incarnation)
    });
}

fn destroyer_entry() {
    DESTROY_READY.store(true, Ordering::Release);
    let mut seen = 0u64;
    while !DESTROY_STOP.load(Ordering::Acquire) {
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
    sched::exit_thread(0);
}

fn spawn_destroyer(step: u32) -> Arc<Thread> {
    DESTROY_READY.store(false, Ordering::Release);
    DESTROY_GO.store(0, Ordering::Release);
    DESTROY_DONE.store(0, Ordering::Release);
    DESTROY_STOP.store(false, Ordering::Release);
    let thread = match sched::spawn_kernel_on(2, "km01-a03-destroy", destroyer_entry) {
        Ok(thread) => thread,
        Err(_) => fail(step),
    };
    wait_until(step.saturating_add(1), || {
        DESTROY_READY.load(Ordering::Acquire)
    });
    thread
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

fn stop_destroyer(thread: &Arc<Thread>, step: u32) {
    DESTROY_STOP.store(true, Ordering::Release);
    wait_until(step, || {
        thread.state() == ThreadState::Dead && sched::holder_state(thread.id)[0] == 0
    });
}

fn run_retire_pause(step_base: u32) {
    let destroyer = spawn_destroyer(step_base);
    let space = empty_space(step_base.saturating_add(2));
    let root = space.root().0;
    let incarnation = space.root_incarnation();

    let target = spawn_target(1, root, incarnation, step_base.saturating_add(4));
    wait_target(1, root, incarnation, step_base.saturating_add(5));
    let asid = mmu::current_asid(1);
    if asid == 0 || mmu::asid_for_root(root) != Some(asid) {
        fail(step_base.saturating_add(6));
    }
    stop_target(1, &target, step_base.saturating_add(7));
    drop(target);

    let frozen = frame::stats().free_bytes;
    let retirements_before = mmu::user_root_retirements();
    let invalidations_before = mmu::user_root_retirement_invalidations();
    let flushes_before = mmu::tlb_cost_counters().all_flushes;
    mmu::arm_retire_pause();
    let sequence = queue_destruction(space, step_base.saturating_add(8));
    wait_until(step_base.saturating_add(9), mmu::retire_pause_reached);

    // The invalidation is complete and the lease already retired, but the old root/table frames
    // have not been detached or returned to the allocator yet.
    let retirements = mmu::user_root_retirements().saturating_sub(retirements_before);
    let invalidations =
        mmu::user_root_retirement_invalidations().saturating_sub(invalidations_before);
    let flushes = mmu::tlb_cost_counters()
        .all_flushes
        .saturating_sub(flushes_before);
    if retirements != 1 {
        fail(step_base.saturating_add(100));
    }
    if invalidations != 1 {
        fail(step_base.saturating_add(101));
    }
    if flushes == 0 {
        fail(step_base.saturating_add(102));
    }
    if frame::stats().free_bytes != frozen {
        fail(step_base.saturating_add(103));
    }
    if mmu::asid_for_root(root).is_some() {
        fail(step_base.saturating_add(104));
    }

    mmu::release_retire_pause();
    mmu::disarm_retire_pause();
    wait_destruction(sequence, step_base.saturating_add(11));
    if frame::stats().free_bytes < frozen.saturating_add(PAGE)
        || mmu::asid_for_root(root).is_some()
        || ROOT_LIFECYCLE.validate_binding(root, incarnation)
        || ROOT_LIFECYCLE.is_retiring(incarnation)
    {
        fail(step_base.saturating_add(12));
    }
    stop_destroyer(&destroyer, step_base.saturating_add(13));
    drop(destroyer);
    kprintln!("km01-a03: retire-pause ok");
}

fn run_root_reuse(step_base: u32) -> UserAddressSpace {
    // Old root: sparse mapping, including a present supervisor-only PROT_NONE leaf.
    let mut old = empty_space(step_base);
    let rw = (prot::READ | prot::WRITE) as u8;
    map_anonymous(&mut old, OLD_VA_A, rw, step_base.saturating_add(1));
    map_anonymous(&mut old, OLD_VA_B, rw, step_base.saturating_add(2));
    prot_none_transition(&mut old, OLD_VA_NONE, step_base.saturating_add(3));
    let old_root = old.root().0;
    let old_incarnation = old.root_incarnation();
    let mut old_tables: Vec<u64> = Vec::new();
    record_table_path(
        old_root,
        OLD_VA_A,
        &mut old_tables,
        step_base.saturating_add(12),
    );
    record_table_path(
        old_root,
        OLD_VA_B,
        &mut old_tables,
        step_base.saturating_add(16),
    );
    record_table_path(
        old_root,
        OLD_VA_NONE,
        &mut old_tables,
        step_base.saturating_add(20),
    );
    if old_tables.is_empty() {
        fail(step_base.saturating_add(24));
    }

    // Install and inspect the old root on CPU 1 and migrate it to CPU 2.
    let target = spawn_target(1, old_root, old_incarnation, step_base.saturating_add(25));
    wait_target(1, old_root, old_incarnation, step_base.saturating_add(26));
    let old_asid = mmu::current_asid(1);
    if old_asid == 0
        || mmu::asid_for_root(old_root) != Some(old_asid)
        || !mmu::asid_ownership_intact(old_root, old_asid)
    {
        fail(step_base.saturating_add(27));
    }
    stop_target(1, &target, step_base.saturating_add(28));
    drop(target);

    let target = spawn_target(2, old_root, old_incarnation, step_base.saturating_add(31));
    wait_target(2, old_root, old_incarnation, step_base.saturating_add(32));
    if mmu::current_asid(2) != old_asid || mmu::asid_for_root(old_root) != Some(old_asid) {
        fail(step_base.saturating_add(33));
    }
    stop_target(2, &target, step_base.saturating_add(34));
    drop(target);

    // Destroy the old root before ASID exhaustion. Its lease must be retired and the completed
    // all-ASID/global invalidation must precede release of every old table and data frame.
    let free_before = frame::stats().free_bytes;
    let rollovers_before = mmu::asid_rollovers();
    let retirements_before = mmu::user_root_retirements();
    let invalidations_before = mmu::user_root_retirement_invalidations();
    drop(old);
    if mmu::asid_rollovers() != rollovers_before
        || mmu::asid_for_root(old_root).is_some()
        || mmu::user_root_retirements().saturating_sub(retirements_before) != 1
        || mmu::user_root_retirement_invalidations().saturating_sub(invalidations_before) != 1
        || ROOT_LIFECYCLE.validate_binding(old_root, old_incarnation)
        || ROOT_LIFECYCLE.is_retiring(old_incarnation)
    {
        fail(step_base.saturating_add(35));
    }
    let expected_release = PAGE.saturating_mul(
        u64::try_from(old_tables.len())
            .unwrap_or(u64::MAX)
            .saturating_add(4),
    );
    if frame::stats().free_bytes < free_before.saturating_add(expected_release) {
        fail(step_base.saturating_add(36));
    }

    // Reuse an old intermediate-table PA for unrelated raw storage before root-PA reuse.
    let mut raw_frames: Vec<frame::PhysAddr> = Vec::new();
    let mut marker = None;
    let mut raw_probe = 0usize;
    while raw_probe < MAX_RAW_FRAMES && marker.is_none() {
        let Some(raw) = frame::alloc_zeroed_frame() else {
            fail(step_base.saturating_add(37));
        };
        raw_frames.push(raw);
        if old_tables.contains(&raw.0) {
            marker = Some(raw);
        }
        raw_probe = raw_probe.saturating_add(1);
    }
    let Some(marker) = marker else {
        fail(step_base.saturating_add(38));
    };
    let pointer = frame::phys_to_virt(marker);
    if pointer.is_null() {
        fail(step_base.saturating_add(39));
    }
    // SAFETY: `marker` is an allocated 4 KiB frame owned by this test and mapped by the direct
    // map; writing one byte validates reuse as unrelated storage.
    unsafe {
        pointer.write_volatile(0xa3);
    }
    for raw in raw_frames.iter().copied() {
        if raw != marker {
            let _ = frame::free_frame(raw);
        }
    }

    // Reuse the old root PA before ASID exhaustion. Its recycled frame must receive a fresh
    // incarnation and a fresh ASID lease only after installation.
    let mut probes: Vec<UserAddressSpace> = Vec::new();
    let mut new_space = None;
    let mut old_table_reused_in_probe = false;
    let mut probe = 0usize;
    while probe < MAX_RECYCLE_PROBES {
        let space = empty_space(step_base.saturating_add(40));
        if old_tables.contains(&space.root().0) {
            old_table_reused_in_probe = true;
        }
        if space.root().0 == old_root {
            new_space = Some(space);
            break;
        }
        probes.push(space);
        probe = probe.saturating_add(1);
    }
    let Some(mut new_space) = new_space else {
        fail(step_base.saturating_add(41));
    };
    let new_root = new_space.root().0;
    let new_incarnation = new_space.root_incarnation();
    if new_root != old_root
        || new_incarnation == old_incarnation
        || ROOT_LIFECYCLE.is_retiring(new_incarnation)
        || !ROOT_LIFECYCLE.validate_binding(new_root, new_incarnation)
        || mmu::asid_for_root(new_root).is_some()
    {
        fail(step_base.saturating_add(42));
    }

    // New root: a different sparse mapping layout, plus PROT_NONE transition checks.
    map_anonymous(&mut new_space, NEW_VA_A, rw, step_base.saturating_add(43));
    map_anonymous(&mut new_space, NEW_VA_B, rw, step_base.saturating_add(44));
    prot_none_transition(&mut new_space, NEW_VA_NONE, step_base.saturating_add(45));
    if translate_present(&mut new_space, OLD_VA_A)
        || translate_present(&mut new_space, OLD_VA_B)
        || translate_present(&mut new_space, OLD_VA_NONE)
        || !translate_present(&mut new_space, NEW_VA_A)
        || !translate_present(&mut new_space, NEW_VA_B)
        || !translate_present(&mut new_space, NEW_VA_NONE)
    {
        fail(step_base.saturating_add(54));
    }
    let marker_pointer = frame::phys_to_virt(marker);
    // SAFETY: the frame is still owned by this test and its direct-map mapping is unchanged.
    if marker_pointer.is_null() || unsafe { marker_pointer.read_volatile() } != 0xa3 {
        fail(step_base.saturating_add(55));
    }
    kprintln!("km01-a03: prot-none ok");

    // Install the reused root on the same CPU that ran the old root, then on a different CPU.
    let target = spawn_target(1, new_root, new_incarnation, step_base.saturating_add(56));
    wait_target(1, new_root, new_incarnation, step_base.saturating_add(57));
    let new_asid = mmu::current_asid(1);
    if new_asid == 0
        || new_asid == old_asid
        || mmu::asid_for_root(new_root) != Some(new_asid)
        || !mmu::asid_ownership_intact(new_root, new_asid)
    {
        fail(step_base.saturating_add(58));
    }
    stop_target(1, &target, step_base.saturating_add(59));
    drop(target);

    let target = spawn_target(2, new_root, new_incarnation, step_base.saturating_add(62));
    wait_target(2, new_root, new_incarnation, step_base.saturating_add(63));
    if mmu::current_asid(2) != new_asid
        || mmu::asid_for_root(new_root) != Some(new_asid)
        || !mmu::asid_ownership_intact(new_root, new_asid)
    {
        fail(step_base.saturating_add(64));
    }
    stop_target(2, &target, step_base.saturating_add(65));
    drop(target);

    let _ = frame::free_frame(marker);
    drop(probes);
    kprintln!("km01-a03: root-reuse ok");
    kprintln!(
        "km01-a03: reuse root={:#x} old-asid={} new-asid={}",
        new_root,
        old_asid,
        new_asid
    );
    kprintln!(
        "km01-a03: reuse tables={} raw=1 probe={}",
        old_tables.len(),
        u8::from(old_table_reused_in_probe)
    );
    new_space
}

fn stress_worker() {
    let cpu = crate::arch::percpu::this_cpu();
    let flags = crate::sync::disable_interrupts();
    while !STRESS_START.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let Some(empty_root) = paging::empty_user_root().map(|root| root.0) else {
        fail(900);
    };
    let Some(empty_incarnation) = paging::empty_user_root_incarnation() else {
        fail(901);
    };
    let shared_root = STRESS_SHARED_ROOT.load(Ordering::Acquire);
    let shared_incarnation =
        RootIncarnation::from_raw(STRESS_SHARED_INCARNATION.load(Ordering::Acquire));
    let mut current_root = 0u64;
    let mut current_asid = 0u8;
    let mut pool_cursor = 0usize;
    let mut trial = 0u64;
    while trial < STRESS_LOOPS && !STRESS_STOP.load(Ordering::Acquire) {
        if current_root != 0
            && current_root != empty_root
            && (current_asid == 0 || !mmu::asid_ownership_intact(current_root, current_asid))
        {
            fail(902);
        }
        let (target_root, target_incarnation) = match trial % 23 {
            0 => (empty_root, empty_incarnation),
            1 => (shared_root, shared_incarnation),
            _ => {
                let index = pool_cursor % STRESS_POOL;
                pool_cursor = pool_cursor.saturating_add(1);
                let root = STRESS_POOL_BASE.saturating_add((index as u64).saturating_mul(PAGE));
                let token = RootIncarnation::from_raw(
                    STRESS_TOKENS
                        .get(index)
                        .map(|slot| slot.load(Ordering::Acquire))
                        .unwrap_or(0),
                );
                (root, token)
            }
        };
        if !mmu::switch_ttbr0(target_root, target_incarnation, 0) {
            fail(903);
        }
        let installed_asid = mmu::current_asid(cpu);
        if target_root == empty_root {
            if installed_asid != 0 || mmu::current_user_root(cpu) != empty_root {
                fail(904);
            }
            STRESS_EMPTY_SWITCHES.fetch_add(1, Ordering::Relaxed);
        } else if installed_asid == 0
            || mmu::asid_for_root(target_root) != Some(installed_asid)
            || !mmu::asid_ownership_intact(target_root, installed_asid)
        {
            fail(905);
        } else if target_root == shared_root {
            STRESS_SHARED_SWITCHES.fetch_add(1, Ordering::Relaxed);
        }
        current_root = target_root;
        current_asid = installed_asid;
        STRESS_SWITCHES.fetch_add(1, Ordering::Relaxed);
        trial = trial.saturating_add(1);
    }
    if !mmu::switch_ttbr0(empty_root, empty_incarnation, 0) {
        fail(906);
    }
    crate::sync::restore_interrupts(flags);
    STRESS_DONE.fetch_add(1, Ordering::AcqRel);
    sched::exit_thread(0)
}

fn run_concurrent_rollover(shared: &UserAddressSpace, step_base: u32) {
    let shared_root = shared.root().0;
    let shared_incarnation = shared.root_incarnation();
    STRESS_SHARED_ROOT.store(shared_root, Ordering::Release);
    STRESS_SHARED_INCARNATION.store(shared_incarnation.raw(), Ordering::Release);
    for index in 0..STRESS_POOL {
        let root = STRESS_POOL_BASE.saturating_add((index as u64).saturating_mul(PAGE));
        let token = match ROOT_LIFECYCLE.register_root(root) {
            Ok(token) => token,
            Err(_) => fail(step_base),
        };
        if let Some(slot) = STRESS_TOKENS.get(index) {
            slot.store(token.raw(), Ordering::Release);
        }
    }
    STRESS_START.store(false, Ordering::Release);
    STRESS_STOP.store(false, Ordering::Release);
    STRESS_DONE.store(0, Ordering::Release);
    STRESS_SWITCHES.store(0, Ordering::Release);
    STRESS_EMPTY_SWITCHES.store(0, Ordering::Release);
    STRESS_SHARED_SWITCHES.store(0, Ordering::Release);
    let rollovers_before = mmu::asid_rollovers();
    if sched::spawn_kernel_on(1, "km01-a03-stress1", stress_worker).is_err()
        || sched::spawn_kernel_on(2, "km01-a03-stress2", stress_worker).is_err()
    {
        fail(step_base.saturating_add(1));
    }
    STRESS_START.store(true, Ordering::Release);

    // Concurrently destroy fresh roots while rollover/migration/empty-root switching is active.
    let retirements_before = mmu::user_root_retirements();
    let invalidations_before = mmu::user_root_retirement_invalidations();
    let mut destroyed = 0u64;
    while destroyed < 8 {
        let space = empty_space(step_base.saturating_add(2));
        drop(space);
        destroyed = destroyed.saturating_add(1);
    }
    if mmu::user_root_retirements().saturating_sub(retirements_before) != 8
        || mmu::user_root_retirement_invalidations().saturating_sub(invalidations_before) != 8
    {
        fail(step_base.saturating_add(3));
    }
    wait_until(step_base.saturating_add(4), || {
        STRESS_DONE.load(Ordering::Acquire) == 2
    });
    STRESS_STOP.store(true, Ordering::Release);
    let switches = STRESS_SWITCHES.load(Ordering::Acquire);
    let rollovers = mmu::asid_rollovers().saturating_sub(rollovers_before);
    let empty = STRESS_EMPTY_SWITCHES.load(Ordering::Acquire);
    let shared_switches = STRESS_SHARED_SWITCHES.load(Ordering::Acquire);
    if switches < STRESS_LOOPS.saturating_mul(2)
        || rollovers == 0
        || empty == 0
        || shared_switches == 0
        || !ROOT_LIFECYCLE.validate_binding(shared_root, shared_incarnation)
    {
        fail(step_base.saturating_add(5));
    }
    kprintln!("km01-a03: concurrent-rollover ok");
    kprintln!(
        "km01-a03: rollover switches={} rollovers={}",
        switches,
        rollovers
    );
    kprintln!(
        "km01-a03: rollover empty={} shared={}",
        empty,
        shared_switches
    );
}

fn monitor() {
    if sched::smp::online_cpus() < 3 {
        fail(1);
    }
    run_retire_pause(10);
    let shared = run_root_reuse(80);
    run_concurrent_rollover(&shared, 220);
    drop(shared);
    kprintln!("km01-a03: ok");
    boot::exit_qemu(0x10);
}

/// Run the KM01-A03 Arm root-incarnation and invalidation self-test; exits QEMU on success or
/// failure.
pub fn run() -> ! {
    if sched::spawn_kernel_on(0, "km01-a03-monitor", monitor).is_err() {
        fail(200);
    }
    sched::start()
}
