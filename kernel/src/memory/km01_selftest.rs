// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `selftest=km01`: direct page-table retirement invariant proof on live objects.
//!
//! The local rows drive the real kernel mapper and physical frame allocator: detached table
//! frames must stay allocated until completion is confirmed, then return exactly once. The SMP
//! rows install a real user page-table root on an application processor and inject delayed and
//! failed remote TLB acknowledgements. A failed completion must quarantine both data and table
//! frames; a root that is still published must quarantine its whole tree.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use raven_abi::types::prot;
use raven_rmm::{
    DETACHED_TABLES_CAPACITY, DetachedTables, MapError, PageFlags, PageSize, PhysAddr, VirtAddr,
};

use crate::boot;
use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::frame;
use crate::memory::table_retire;
use crate::memory::uspace::{self, UserAddressSpace};
use crate::sched::sleep;
use crate::sched::thread::ThreadState;
use crate::sched::{self, smp};
use crate::time;

const PAGE: u64 = 4096;
const LOCAL_BASE: u64 = 0x0000_0040_0000_0000;
const USER_BASE: u64 = 0x0000_0000_5000_0000;
const REMOTE_DELAY_NS: u64 = 150_000_000;
const WAIT_NS: u64 = 2_000_000_000;

static TARGET_READY: AtomicBool = AtomicBool::new(false);
static TARGET_STOP: AtomicBool = AtomicBool::new(false);
static TARGET_DONE: AtomicBool = AtomicBool::new(false);
static TARGET_CPU: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn fail(step: u32) -> ! {
    kprintln!("km01: failed step={step}");
    boot::exit_qemu(0x11);
}

fn new_root() -> AddressSpace {
    match AddressSpace::new() {
        Ok(space) => space,
        Err(_) => fail(1),
    }
}

fn alloc_frame() -> frame::PhysAddr {
    match frame::alloc_zeroed_frame() {
        Some(frame) => frame,
        None => fail(2),
    }
}

fn free_frame(frame: frame::PhysAddr) {
    let _ = frame::free_frame(frame);
}

fn map_page(space: &mut AddressSpace, address: u64, physical: frame::PhysAddr) {
    let Some(virt) = VirtAddr::new(address) else {
        fail(3);
    };
    let mapper = match space.mapper() {
        Ok(mapper) => mapper,
        Err(_) => fail(4),
    };
    let mut mapper = mapper;
    if mapper
        .map(
            virt,
            PhysAddr(physical.0),
            PageFlags::user_rw(),
            PageSize::Size4K,
        )
        .is_err()
    {
        fail(5);
    }
}

fn unmap_retiring(
    space: &mut AddressSpace,
    address: u64,
    detached: &mut DetachedTables,
) -> PhysAddr {
    let Some(virt) = VirtAddr::new(address) else {
        fail(6);
    };
    let mut mapper = match space.mapper() {
        Ok(mapper) => mapper,
        Err(_) => fail(7),
    };
    match mapper.unmap_retiring(virt, detached) {
        Ok(physical) => physical,
        Err(_) => fail(8),
    }
}

fn translate(space: &mut AddressSpace, address: u64) -> Option<PhysAddr> {
    let virt = VirtAddr::new(address)?;
    let mut mapper = space.mapper().ok()?;
    mapper.translate(virt).map(|(physical, _, _)| physical)
}

fn release_confirmed(
    space: &AddressSpace,
    address: u64,
    len: u64,
    detached: DetachedTables,
    expected: usize,
    step: u32,
) {
    let mut pending = table_retire::PendingTableRetirement::new(
        space.root().0,
        space.root_incarnation(),
        crate::memory::protect_complete::RetirementScope::range(address, len),
        detached,
    );
    let completion = crate::sched::smp::shootdown::flush_range_for_root_request(pending.request());
    let released = match pending.complete(completion) {
        Ok(table_retire::TableDisposition::Release(confirmed)) => confirmed.release(),
        Ok(table_retire::TableDisposition::Quarantine(_)) | Err(_) => fail(step),
    };
    if released != expected {
        fail(step);
    }
}

fn test_single_without_pruning() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let first = alloc_frame();
    let second = alloc_frame();
    map_page(&mut space, LOCAL_BASE, first);
    map_page(&mut space, LOCAL_BASE + PAGE, second);
    let mut detached = DetachedTables::new();
    let unmapped = unmap_retiring(&mut space, LOCAL_BASE, &mut detached);
    if unmapped.0 != first.0 || !detached.is_empty() {
        fail(10);
    }
    if translate(&mut space, LOCAL_BASE).is_some()
        || translate(&mut space, LOCAL_BASE + PAGE).map(|p| p.0) != Some(second.0)
    {
        fail(11);
    }
    free_frame(first);
    free_frame(second);
    drop(space);
    if frame::stats().free_bytes != free_before {
        fail(12);
    }
    kprintln!("km01: single-no-prune ok");
}

fn test_pruning_and_completion_gate() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let mapped_free = frame::stats().free_bytes;
    let mut detached = DetachedTables::new();
    let unmapped = unmap_retiring(&mut space, LOCAL_BASE, &mut detached);
    if unmapped.0 != data.0 || detached.len() != 3 {
        fail(20);
    }
    if frame::stats().free_bytes != mapped_free {
        fail(21);
    }
    // The detached table frames must not be handed out by the allocator before completion.
    let mut probes = [frame::PhysAddr(0); 8];
    let mut probe_count = 0usize;
    while probe_count < probes.len() {
        let probe = alloc_frame();
        if detached.as_slice().iter().any(|frame| frame.0 == probe.0) {
            fail(22);
        }
        if let Some(slot) = probes.get_mut(probe_count) {
            *slot = probe;
        }
        probe_count = probe_count.saturating_add(1);
    }
    for probe in probes.iter().take(probe_count) {
        free_frame(*probe);
    }
    if frame::stats().free_bytes != mapped_free {
        fail(23);
    }
    let tables = detached.len();
    release_confirmed(&space, LOCAL_BASE, PAGE, detached, tables, 24);
    let released_bytes = PAGE.saturating_mul(u64::try_from(tables).unwrap_or(u64::MAX));
    if frame::stats().free_bytes != mapped_free.saturating_add(released_bytes) {
        fail(25);
    }
    free_frame(data);
    drop(space);
    if frame::stats().free_bytes != free_before {
        fail(26);
    }
    kprintln!("km01: pruning-gate ok tables=3");
}

fn test_range_and_partial_failure() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let mut detached = DetachedTables::new();
    let Some(virt) = VirtAddr::new(LOCAL_BASE) else {
        fail(30);
    };
    let result = {
        let mut mapper = match space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(31),
        };
        mapper.unmap_range_retiring(virt, 2 * PAGE, &mut detached)
    };
    if !matches!(result, Err(MapError::NotMapped)) || detached.len() != 3 {
        fail(32);
    }
    if translate(&mut space, LOCAL_BASE).is_some() {
        fail(33);
    }
    release_confirmed(&space, LOCAL_BASE, 2 * PAGE, detached, 3, 34);
    free_frame(data);
    drop(space);
    if frame::stats().free_bytes != free_before {
        fail(35);
    }

    // Full contiguous range across two leaf tables.
    let pages = 512u64 + 1;
    let mut frames: Vec<PhysAddr> = Vec::new();
    if frames.try_reserve_exact(pages as usize).is_err() {
        fail(36);
    }
    let range_before = frame::stats().free_bytes;
    let mut range_space = new_root();
    let mut index = 0u64;
    while index < pages {
        let physical = alloc_frame();
        frames.push(PhysAddr(physical.0));
        index = index.saturating_add(1);
    }
    let Some(range_virt) = VirtAddr::new(LOCAL_BASE) else {
        fail(37);
    };
    let mapped = {
        let mut mapper = match range_space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(38),
        };
        mapper.map_fresh_pages(range_virt, frames.as_slice(), PageFlags::user_rw())
    };
    if mapped != Ok(pages) {
        fail(39);
    }
    let mut range_detached = DetachedTables::new();
    let result = {
        let mut mapper = match range_space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(40),
        };
        mapper.unmap_range_retiring(range_virt, pages * PAGE, &mut range_detached)
    };
    match result {
        Ok(range) if range.leaves == pages => {}
        _ => fail(41),
    }
    if range_detached.len() != 4 {
        fail(42);
    }
    release_confirmed(
        &range_space,
        LOCAL_BASE,
        pages * PAGE,
        range_detached,
        4,
        43,
    );
    for physical in &frames {
        free_frame(frame::PhysAddr(physical.0));
    }
    drop(range_space);
    if frame::stats().free_bytes != range_before {
        fail(44);
    }
    drop(frames);
    kprintln!("km01: range-partial ok partial-detached=3 range-detached=4");
}

fn test_mapping_replacement() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let first = alloc_frame();
    let second = alloc_frame();
    map_page(&mut space, LOCAL_BASE, first);
    let table_free = frame::stats().free_bytes;
    let Some(virt) = VirtAddr::new(LOCAL_BASE) else {
        fail(50);
    };
    {
        let mut mapper = match space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(51),
        };
        if mapper.unmap(virt).map(|p| p.0) != Ok(first.0) {
            fail(52);
        }
    }
    if frame::stats().free_bytes != table_free {
        fail(53);
    }
    map_page(&mut space, LOCAL_BASE, second);
    if frame::stats().free_bytes != table_free {
        fail(54);
    }
    if translate(&mut space, LOCAL_BASE).map(|p| p.0) != Some(second.0) {
        fail(55);
    }
    free_frame(first);
    free_frame(second);
    drop(space);
    if frame::stats().free_bytes != free_before {
        fail(56);
    }
    kprintln!("km01: replacement ok");
}

fn test_capacity_and_conservation() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let count = DETACHED_TABLES_CAPACITY + 1;
    let mut unmapped_frames = [frame::PhysAddr(0); DETACHED_TABLES_CAPACITY + 1];
    let mut index = 0usize;
    while index < count {
        let address =
            LOCAL_BASE.saturating_add((index as u64).saturating_mul(PageSize::Size2M.bytes()));
        let data = alloc_frame();
        map_page(&mut space, address, data);
        index = index.saturating_add(1);
    }
    let mut detached = DetachedTables::new();
    index = 0;
    while index < count {
        let address =
            LOCAL_BASE.saturating_add((index as u64).saturating_mul(PageSize::Size2M.bytes()));
        let unmapped = unmap_retiring(&mut space, address, &mut detached);
        if let Some(slot) = unmapped_frames.get_mut(index) {
            *slot = frame::PhysAddr(unmapped.0);
        }
        index = index.saturating_add(1);
    }
    if detached.len() != DETACHED_TABLES_CAPACITY {
        fail(60);
    }
    let last = LOCAL_BASE
        .saturating_add((DETACHED_TABLES_CAPACITY as u64).saturating_mul(PageSize::Size2M.bytes()));
    if translate(&mut space, last).is_some() {
        fail(61);
    }
    // The overflow table stayed attached; remapping the same address reuses it without another
    // table allocation.
    let replacement = alloc_frame();
    map_page(&mut space, last, replacement);
    let mut last_detached = DetachedTables::new();
    let last_unmapped = unmap_retiring(&mut space, last, &mut last_detached);
    if last_unmapped.0 != replacement.0 || last_detached.len() != 3 {
        fail(62);
    }
    release_confirmed(&space, last, PAGE, last_detached, 3, 63);
    free_frame(replacement);
    let capacity = detached.len();
    let capacity_span = PageSize::Size2M
        .bytes()
        .saturating_mul(DETACHED_TABLES_CAPACITY as u64);
    release_confirmed(&space, LOCAL_BASE, capacity_span, detached, capacity, 64);
    for physical in &unmapped_frames {
        free_frame(*physical);
    }
    drop(space);
    // Every data frame, the detached tables, the overflow table and upper tables returned.
    if frame::stats().free_bytes != free_before {
        fail(65);
    }
    kprintln!(
        "km01: capacity-conservation ok overflow-attached=1 released={}",
        capacity
    );
}

fn test_address_space_quarantine_capacity() {
    // Deliberately fill the fixed quarantine record table and prove the overflow path retains
    // ownership without allocating or freeing a single table frame.
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let anchor_data = alloc_frame();
    let anchor = LOCAL_BASE.saturating_add(PageSize::Size2M.bytes());
    map_page(&mut space, anchor, anchor_data);
    let reusable = alloc_frame();
    let slots_before = table_retire::overflow_records();
    let quarantined_before = table_retire::quarantined_tables();
    let iterations = table_retire::QUARANTINE_RECORD_SLOTS + 2;
    let mut iteration = 0usize;
    while iteration < iterations {
        map_page(&mut space, LOCAL_BASE, reusable);
        let mut detached = DetachedTables::new();
        let unmapped = unmap_retiring(&mut space, LOCAL_BASE, &mut detached);
        if unmapped.0 != reusable.0 || detached.len() != 1 {
            fail(70);
        }
        table_retire::quarantine_tables(detached);
        iteration = iteration.saturating_add(1);
    }
    if table_retire::overflow_records() <= slots_before {
        fail(72);
    }
    let overflow_tables = table_retire::quarantined_tables().saturating_sub(quarantined_before);
    if overflow_tables != iterations as u64 {
        fail(71);
    }
    let _ = (
        table_retire::overflow_frames(),
        table_retire::overflow_tables(),
        table_retire::overflow_roots(),
    );
    free_frame(reusable);
    free_frame(anchor_data);
    drop(space);
    let leaked_tables = table_retire::quarantined_tables().saturating_sub(quarantined_before);
    if leaked_tables != overflow_tables {
        fail(73);
    }
    let after = frame::stats().free_bytes;
    if after.saturating_add(leaked_tables.saturating_mul(PAGE)) != free_before {
        // The quarantined frames remain allocated; every other allocation (root, anchor data,
        // anchor tables, reusable data) returned.
        fail(74);
    }
    kprintln!(
        "km01: quarantine-capacity ok overflow={} leaked-tables={}",
        table_retire::overflow_records().saturating_sub(slots_before),
        leaked_tables
    );
}

fn test_abandoned_pending_quarantine() {
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let mut detached = DetachedTables::new();
    let unmapped = unmap_retiring(&mut space, LOCAL_BASE, &mut detached);
    if unmapped.0 != data.0 || detached.len() != 3 {
        fail(80);
    }
    let tables_before = table_retire::quarantined_tables();
    let abandoned_before = table_retire::abandoned_table_retirements();
    {
        let _pending = table_retire::PendingTableRetirement::new(
            space.root().0,
            space.root_incarnation(),
            crate::memory::protect_complete::RetirementScope::range(LOCAL_BASE, PAGE),
            detached,
        );
    }
    let tables_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    let abandoned_delta =
        table_retire::abandoned_table_retirements().saturating_sub(abandoned_before);
    if tables_delta != 3 || abandoned_delta != 1 {
        fail(81);
    }
    free_frame(data);
    drop(space);
    kprintln!("km01: abandon-quarantine ok tables={tables_delta}");
}

fn root_on_cpu(cpu: usize) -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        crate::sched::context::published_user_root(cpu)
    }
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch::mmu::current_user_root(cpu)
    }
}

#[cfg(target_arch = "x86_64")]
fn arm_delayed_completion() {
    crate::sched::smp::shootdown::arm_ack_delay(1, REMOTE_DELAY_NS);
}

#[cfg(target_arch = "aarch64")]
fn arm_delayed_completion() {
    crate::sched::smp::shootdown::set_ack_injections(true, false);
}

#[cfg(target_arch = "x86_64")]
fn arm_failed_completion() {
    crate::sched::smp::shootdown::set_failure_injection(true);
}

#[cfg(target_arch = "aarch64")]
fn arm_failed_completion() {
    crate::sched::smp::shootdown::set_ack_injections(false, true);
}

#[cfg(target_arch = "x86_64")]
fn clear_completion_injection() {
    crate::sched::smp::shootdown::set_failure_injection(false);
}

#[cfg(target_arch = "aarch64")]
fn clear_completion_injection() {
    crate::sched::smp::shootdown::set_ack_injections(false, false);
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

fn root_target() {
    // On x86-64 keep maskable interrupts disabled while parked: the NMI shootdown path is then
    // the only delivered handler, so a delayed acknowledgement cannot be raced by the pending
    // fixed IPI consuming an already-armed delay. Both deliveries are idempotent by sequence.
    #[cfg(target_arch = "x86_64")]
    // SAFETY: `cli` is a ring-0 instruction; the target restores IF before exiting.
    unsafe {
        core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
    }
    TARGET_CPU.store(smp::percpu::this_cpu(), Ordering::Release);
    TARGET_READY.store(true, Ordering::Release);
    while !TARGET_STOP.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: balances the `cli` above before the kernel thread returns to the scheduler.
    unsafe {
        core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
    }
    TARGET_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn start_root_target(
    root: u64,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
) -> alloc::sync::Arc<sched::thread::Thread> {
    TARGET_READY.store(false, Ordering::Release);
    TARGET_STOP.store(false, Ordering::Release);
    TARGET_DONE.store(false, Ordering::Release);
    let thread = match sched::spawn_kernel_on_root(1, "km01-root", root_target, root, incarnation) {
        Ok(thread) => thread,
        Err(_) => fail(80),
    };
    wait_until(81, || TARGET_READY.load(Ordering::Acquire));
    wait_until(82, || root_on_cpu(1) == root);
    thread
}

fn stop_root_target(root: u64, thread: &alloc::sync::Arc<sched::thread::Thread>) {
    TARGET_STOP.store(true, Ordering::Release);
    wait_until(83, || TARGET_DONE.load(Ordering::Acquire));
    wait_until(84, || root_on_cpu(1) != root);
    wait_until(86, || thread.state() == ThreadState::Dead);
    // Let the exit path publish the idle context before dropping the test root.
    sleep::sleep_ns(2_000_000);
}

fn user_space() -> UserAddressSpace {
    let aspace = new_root();
    match UserAddressSpace::try_new(aspace) {
        Ok(space) => space,
        Err(_) => fail(85),
    }
}

fn test_remote_completion() {
    if smp::online_cpus() < 2 {
        fail(90);
    }
    let rw = (prot::READ | prot::WRITE) as u8;
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err() {
        fail(91);
    }
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let target = start_root_target(root, incarnation);
    let free_before = frame::stats().free_bytes;

    // Delayed remote acknowledgement: no frame is returned before finish returns, and the
    // completion waits for the injected delay.
    let deferred = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(92),
    };
    if frame::stats().free_bytes != free_before {
        fail(93);
    }
    arm_delayed_completion();
    let started = time::now_ns();
    let completed = deferred.finish();
    let elapsed = time::now_ns().saturating_sub(started);
    if !completed || elapsed < REMOTE_DELAY_NS / 2 {
        fail(94);
    }
    let after_delay = frame::stats().free_bytes;
    if after_delay <= free_before {
        fail(95);
    }

    // Failed remote completion: retain every data and detached table frame in quarantine and
    // record the failure without freeing anything.
    if space
        .map_anonymous(USER_BASE.saturating_add(PageSize::Size2M.bytes()), PAGE, rw)
        .is_err()
    {
        fail(96);
    }
    let free_before_fail = frame::stats().free_bytes;
    let deferred = match space.unmap(USER_BASE.saturating_add(PageSize::Size2M.bytes()), PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(97),
    };
    let data_before = uspace::quarantined_frames();
    let tables_before = uspace::quarantined_tables();
    let ranges_before = uspace::quarantined_ranges();
    arm_failed_completion();
    let completed = deferred.finish();
    clear_completion_injection();
    if completed {
        fail(98);
    }
    let data_delta = uspace::quarantined_frames().saturating_sub(data_before);
    let table_delta = uspace::quarantined_tables().saturating_sub(tables_before);
    let range_delta = uspace::quarantined_ranges().saturating_sub(ranges_before);
    if data_delta != 1 || table_delta == 0 || range_delta != 1 {
        fail(99);
    }
    if frame::stats().free_bytes != free_before_fail {
        fail(100);
    }
    kprintln!(
        "km01: remote-completion ok delayed_ms={}",
        elapsed / 1_000_000
    );
    kprintln!(
        "km01: failed-quarantine data={} tables={}",
        data_delta,
        table_delta
    );

    // A destroyed root that is still published on an application processor must retain its whole
    // tree in quarantine instead of clearing or freeing any table frame.
    if space
        .map_anonymous(
            USER_BASE.saturating_add(PageSize::Size2M.bytes().saturating_mul(2)),
            PAGE,
            rw,
        )
        .is_err()
    {
        fail(101);
    }
    let roots_before = uspace::quarantined_roots();
    let tables_before = uspace::quarantined_tables();
    let free_before_drop = frame::stats().free_bytes;
    drop(space);
    let root_delta = uspace::quarantined_roots().saturating_sub(roots_before);
    let table_delta = uspace::quarantined_tables().saturating_sub(tables_before);
    if root_delta != 1 || table_delta < 4 {
        fail(102);
    }
    // Only the mapped data frame could be freed by data teardown; the root tree stays owned.
    if frame::stats().free_bytes > free_before_drop.saturating_add(PAGE) {
        fail(103);
    }
    kprintln!(
        "km01: root-quarantine ok roots={} tables={}",
        root_delta,
        table_delta
    );
    stop_root_target(root, &target);
    drop(target);
}

fn monitor() {
    test_single_without_pruning();
    test_pruning_and_completion_gate();
    test_range_and_partial_failure();
    test_mapping_replacement();
    test_capacity_and_conservation();
    test_remote_completion();
    test_address_space_quarantine_capacity();
    test_abandoned_pending_quarantine();
    kprintln!("km01: ok");
    boot::exit_qemu(0x10);
}

/// Run the KM-01 retirement self-test; exits QEMU on success or failure.
pub fn run() -> ! {
    if sched::spawn_kernel_on(0, "km01-monitor", monitor).is_err() {
        fail(110);
    }
    sched::start()
}

const _: () = {
    assert!(PAGE == 4096);
};
