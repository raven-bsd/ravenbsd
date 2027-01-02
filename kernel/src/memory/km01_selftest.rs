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
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::prot;
use raven_kmem::Shared as MemShared;
#[cfg(target_arch = "aarch64")]
use raven_rmm::Aarch64Encoding as TestEncoding;
#[cfg(target_arch = "x86_64")]
use raven_rmm::X86_64Encoding as TestEncoding;
use raven_rmm::{
    DETACHED_TABLES_CAPACITY, MapError, PageFlags, PageList, PageSize, PhysAddr, VirtAddr,
};
use raven_usercopy::UserSlice;
use raven_vma::Backing;

use crate::boot;
use crate::initfs;
use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::frame;
use crate::memory::heap;
use crate::memory::paging;
use crate::memory::root_lifecycle::{ROOT_LIFECYCLE, RootIncarnation};
use crate::memory::table_retire;
use crate::memory::uspace::{self, InheritIdentity, MapInherit, UserAddressSpace};
use crate::process;
use crate::process::handle::{FillFrame, MemObject};
use crate::sched::sleep;
use crate::sched::thread::ThreadState;
use crate::sched::{self, smp};
use crate::time;
use crate::usercopy::copy_from_user;

const PAGE: u64 = 4096;
const LOCAL_BASE: u64 = 0x0000_0040_0000_0000;
const USER_BASE: u64 = 0x0000_0000_5000_0000;
const REMOTE_DELAY_NS: u64 = 150_000_000;
const WAIT_NS: u64 = 2_000_000_000;

static TARGET_READY: AtomicBool = AtomicBool::new(false);
static TARGET_STOP: AtomicBool = AtomicBool::new(false);
static TARGET_DONE: AtomicBool = AtomicBool::new(false);
static TARGET_ACTIVE_ARM: AtomicBool = AtomicBool::new(false);
static TARGET_READER_READY: AtomicBool = AtomicBool::new(false);
static TARGET_ACCESS_FAILED: AtomicBool = AtomicBool::new(false);
static TARGET_PHASE1_ACK: AtomicBool = AtomicBool::new(false);
static TARGET_PHASE2_ACK: AtomicBool = AtomicBool::new(false);
static TARGET_ACCESS_PHASE: AtomicU64 = AtomicU64::new(0);
static TARGET_INCARNATION: AtomicU64 = AtomicU64::new(0);
static TARGET_ACCESS_VA_A: AtomicU64 = AtomicU64::new(0);
static TARGET_ACCESS_VALUE_A: AtomicU32 = AtomicU32::new(0);
static TARGET_ACCESS_VA_B: AtomicU64 = AtomicU64::new(0);
static TARGET_ACCESS_VALUE_B: AtomicU32 = AtomicU32::new(0);

const TARGET_PHASE_IDLE: u64 = 0;
const TARGET_PHASE_RETIRE: u64 = 1;
const TARGET_PHASE_POST_DROP: u64 = 2;
static TARGET_CPU: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static RACE_READY: AtomicBool = AtomicBool::new(false);
static RACE_DONE: AtomicBool = AtomicBool::new(false);
static RACE_OK: AtomicBool = AtomicBool::new(false);
static RACE_DURING_PAUSE: AtomicBool = AtomicBool::new(false);
static RACE_CONTENDED: AtomicBool = AtomicBool::new(false);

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

fn begin_owner(
    space: &AddressSpace,
    start: u64,
    len: u64,
    step: u32,
) -> table_retire::RemovalOwner {
    match table_retire::RemovalOwner::begin(space, start, len) {
        Some(owner) => owner,
        None => fail(step),
    }
}

fn unmap_retiring(
    space: &mut AddressSpace,
    address: u64,
    owner: &mut table_retire::RemovalOwner,
) -> PhysAddr {
    let Some(virt) = VirtAddr::new(address) else {
        fail(6);
    };
    match owner.unmap_page(space, virt) {
        Ok(physical) => physical,
        Err(_) => fail(8),
    }
}

fn translate(space: &mut AddressSpace, address: u64) -> Option<PhysAddr> {
    let virt = VirtAddr::new(address)?;
    let mut mapper = space.mapper().ok()?;
    mapper.translate(virt).map(|(physical, _, _)| physical)
}

fn table_path(root: PhysAddr, address: u64) -> Vec<PhysAddr> {
    paging::collect_table_path::<TestEncoding>(root, address).0
}

fn release_confirmed(owner: table_retire::RemovalOwner, expected: usize, step: u32) {
    let Some(pending) = owner.seal() else {
        fail(step);
    };
    let released = match pending.complete() {
        table_retire::TableCompletion::Released(confirmed) => confirmed.release(),
        table_retire::TableCompletion::Failed(_) => fail(step),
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
    let mut owner = begin_owner(&space, LOCAL_BASE, PAGE, 9);
    let unmapped = unmap_retiring(&mut space, LOCAL_BASE, &mut owner);
    if unmapped.0 != first.0 || owner.detached_len() != 0 {
        fail(10);
    }
    if translate(&mut space, LOCAL_BASE).is_some()
        || translate(&mut space, LOCAL_BASE + PAGE).map(|p| p.0) != Some(second.0)
    {
        fail(11);
    }
    drop(owner);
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
    let mut owner = begin_owner(&space, LOCAL_BASE, PAGE, 19);
    let unmapped = unmap_retiring(&mut space, LOCAL_BASE, &mut owner);
    if unmapped.0 != data.0 || owner.detached_len() != 3 {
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
        if owner.contains_detached_frame(PhysAddr(probe.0)) {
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
    let tables = owner.detached_len();
    release_confirmed(owner, tables, 24);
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
    let partial_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let mapped_before = frame::stats().free_bytes;
    let mut owner = begin_owner(&space, LOCAL_BASE, 2 * PAGE, 29);
    let Some(virt) = VirtAddr::new(LOCAL_BASE) else {
        fail(30);
    };
    let result = owner.unmap_range(&mut space, virt, 2 * PAGE);
    if !matches!(result, Err(MapError::NotMapped))
        || owner.detached_len() != 3
        || !owner.is_failed()
    {
        fail(32);
    }
    if translate(&mut space, LOCAL_BASE).is_some() {
        fail(33);
    }
    let quarantined_before = table_retire::quarantined_tables();
    let abandoned_before = table_retire::abandoned_table_retirements();
    let tables = owner.detached_len();
    let quarantined = owner.abandon();
    drop(quarantined);
    if table_retire::quarantined_tables().saturating_sub(quarantined_before)
        != u64::try_from(tables).unwrap_or(u64::MAX)
        || table_retire::abandoned_table_retirements().saturating_sub(abandoned_before) != 1
    {
        fail(34);
    }
    if frame::stats().free_bytes != mapped_before {
        fail(35);
    }
    free_frame(data);
    drop(space);
    if frame::stats().free_bytes
        != partial_before.saturating_sub(PAGE.saturating_mul(tables as u64))
    {
        fail(36);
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
    let mut range_owner = begin_owner(&range_space, LOCAL_BASE, pages * PAGE, 39);
    let result = range_owner.unmap_range(&mut range_space, range_virt, pages * PAGE);
    match result {
        Ok(range) if range.leaves == pages => {}
        _ => fail(41),
    }
    if range_owner.detached_len() != 4 {
        fail(42);
    }
    release_confirmed(range_owner, 4, 43);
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
    let capacity_span = PageSize::Size2M.bytes().saturating_mul(count as u64);
    let mut owner = begin_owner(&space, LOCAL_BASE, capacity_span, 59);
    index = 0;
    while index < count {
        let address =
            LOCAL_BASE.saturating_add((index as u64).saturating_mul(PageSize::Size2M.bytes()));
        let unmapped = unmap_retiring(&mut space, address, &mut owner);
        if let Some(slot) = unmapped_frames.get_mut(index) {
            *slot = frame::PhysAddr(unmapped.0);
        }
        index = index.saturating_add(1);
    }
    if owner.detached_len() != DETACHED_TABLES_CAPACITY {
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
    let mut last_owner = begin_owner(&space, last, PAGE, 61);
    let last_unmapped = unmap_retiring(&mut space, last, &mut last_owner);
    if last_unmapped.0 != replacement.0 || last_owner.detached_len() != 3 {
        fail(62);
    }
    release_confirmed(last_owner, 3, 63);
    free_frame(replacement);
    let capacity = owner.detached_len();
    release_confirmed(owner, capacity, 64);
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
        let mut owner = begin_owner(&space, LOCAL_BASE, PAGE, 69);
        let unmapped = unmap_retiring(&mut space, LOCAL_BASE, &mut owner);
        if unmapped.0 != reusable.0 || owner.detached_len() != 1 {
            fail(70);
        }
        let quarantined = owner.abandon();
        drop(quarantined);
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
    let mut owner = begin_owner(&space, LOCAL_BASE, PAGE, 79);
    let unmapped = unmap_retiring(&mut space, LOCAL_BASE, &mut owner);
    if unmapped.0 != data.0 || owner.detached_len() != 3 {
        fail(80);
    }
    let tables_before = table_retire::quarantined_tables();
    let abandoned_before = table_retire::abandoned_table_retirements();
    {
        let Some(pending) = owner.seal() else {
            fail(82);
        };
        drop(pending);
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

fn test_capture_partial_removal_quarantines() {
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, USER_BASE, data);
    let table_frames = table_path(space.root(), USER_BASE);
    if table_frames.len() != 3 {
        fail(120);
    }
    let free_before = frame::stats().free_bytes;
    let tables_before = table_retire::quarantined_tables();
    let ranges_before = table_retire::quarantined_ranges();
    let abandoned_before = table_retire::abandoned_table_retirements();
    let removal = crate::ipc::capture::CaptureRemoval::begin(Some(&mut space), USER_BASE, 2);
    let outcome = removal.finish();
    if outcome.releasable() || outcome.removed || outcome.completed {
        fail(121);
    }
    let table_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    let range_delta = table_retire::quarantined_ranges().saturating_sub(ranges_before);
    let abandoned_delta =
        table_retire::abandoned_table_retirements().saturating_sub(abandoned_before);
    if table_delta != 3 || range_delta != 1 || abandoned_delta != 1 {
        fail(122);
    }
    if frame::stats().free_bytes != free_before {
        fail(123);
    }
    // None of the detached prefix tables can be handed back by generic allocator paths.
    for table in &table_frames {
        let physical = frame::PhysAddr(table.0);
        if !frame::is_table_frame(physical)
            || frame::free_frame(physical) != Err(frame::FreeError::TableOwned)
        {
            fail(124);
        }
    }
    let Some(probe) = frame::alloc_frame() else {
        fail(125);
    };
    let mut probes = 0usize;
    while probes < 16 {
        let Some(candidate) = frame::alloc_frame() else {
            fail(126);
        };
        if table_frames.iter().any(|table| table.0 == candidate.0) {
            fail(127);
        }
        free_frame(self::frame::PhysAddr(candidate.0));
        probes = probes.saturating_add(1);
    }
    free_frame(self::frame::PhysAddr(probe.0));
    // Capture-owned data frames follow the same fail-stop ledger on a failed removal path.
    let frames_before = table_retire::quarantined_frames();
    let capture_ranges_before = table_retire::quarantined_ranges();
    let mut capture_frames = PageList::new();
    capture_frames.push(PhysAddr(data.0));
    table_retire::quarantine_capture_frames(capture_frames);
    let frame_delta = table_retire::quarantined_frames().saturating_sub(frames_before);
    let capture_range_delta =
        table_retire::quarantined_ranges().saturating_sub(capture_ranges_before);
    if frame_delta != 1 || capture_range_delta != 1 {
        fail(129);
    }
    drop(space);
    if frame::stats().free_bytes != free_before.saturating_add(PAGE) {
        fail(128);
    }
    kprintln!("km01: capture-partial-quarantine ok tables={table_delta}");
}

fn test_confirmed_drop_quarantine() {
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let table_frames = table_path(space.root(), LOCAL_BASE);
    if table_frames.len() != 3 {
        fail(129);
    }
    let free_before = frame::stats().free_bytes;
    let tables_before = table_retire::quarantined_tables();
    let abandoned_before = table_retire::abandoned_table_retirements();
    let mut owner = begin_owner(&space, LOCAL_BASE, PAGE, 130);
    let _ = unmap_retiring(&mut space, LOCAL_BASE, &mut owner);
    let tables = owner.detached_len();
    let Some(pending) = owner.seal() else {
        fail(131);
    };
    let confirmed = match pending.complete() {
        table_retire::TableCompletion::Released(confirmed) => confirmed,
        table_retire::TableCompletion::Failed(quarantined) => {
            drop(quarantined);
            fail(132);
        }
    };
    if tables != 3 || frame::stats().free_bytes != free_before {
        fail(133);
    }
    drop(confirmed);
    let table_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    let abandoned_delta =
        table_retire::abandoned_table_retirements().saturating_sub(abandoned_before);
    if table_delta != 3 || abandoned_delta != 1 || frame::stats().free_bytes != free_before {
        fail(134);
    }
    for table in &table_frames {
        let physical = frame::PhysAddr(table.0);
        if !frame::is_table_frame(physical)
            || frame::free_frame(physical) != Err(frame::FreeError::TableOwned)
        {
            fail(135);
        }
    }
    free_frame(data);
    drop(space);
    kprintln!("km01: confirmed-quarantine ok tables={table_delta}");
}

fn release_race_helper() {
    RACE_READY.store(true, Ordering::Release);
    while !frame::test_release_pause_reached() {
        core::hint::spin_loop();
    }
    // Observe the paused operation's held ownership lock before attempting the competing
    // return. The producer waits for this observation with a bounded timeout, so a helper
    // descheduled after readiness cannot silently pass by running after the pause is released.
    let observe_start = time::now_ns();
    while !frame::test_observe_release_contention() {
        if time::now_ns().saturating_sub(observe_start) >= 400_000_000 {
            break;
        }
        core::hint::spin_loop();
    }
    RACE_CONTENDED.store(frame::test_release_contention_observed(), Ordering::Release);
    if !RACE_CONTENDED.load(Ordering::Acquire) {
        RACE_DONE.store(true, Ordering::Release);
        sched::exit_thread(0);
    }
    let target = frame::PhysAddr(frame::test_release_pause_current());
    if frame::free_frame(target).is_ok() {
        RACE_OK.store(true, Ordering::Release);
    }
    if frame::test_release_pause_reached() {
        RACE_DURING_PAUSE.store(true, Ordering::Release);
    }
    RACE_DONE.store(true, Ordering::Release);
    sched::exit_thread(0);
}

fn run_release_race(target: frame::PhysAddr, operation: impl FnOnce()) {
    RACE_READY.store(false, Ordering::Release);
    RACE_DONE.store(false, Ordering::Release);
    RACE_OK.store(false, Ordering::Release);
    RACE_DURING_PAUSE.store(false, Ordering::Release);
    RACE_CONTENDED.store(false, Ordering::Release);
    let thread = match sched::spawn_kernel_on(1, "km01-race", release_race_helper) {
        Ok(thread) => thread,
        Err(_) => fail(140),
    };
    wait_until(141, || RACE_READY.load(Ordering::Acquire));
    frame::test_arm_release_pause(target.0);
    operation();
    let timed_out = frame::test_release_contention_timed_out();
    let observed = frame::test_release_contention_observed();
    wait_until(142, || RACE_DONE.load(Ordering::Acquire));
    wait_until(143, || thread.state() == ThreadState::Dead);
    frame::test_disarm_release_pause();
    if RACE_OK.load(Ordering::Acquire)
        || RACE_DURING_PAUSE.load(Ordering::Acquire)
        || !observed
        || !RACE_CONTENDED.load(Ordering::Acquire)
        || timed_out
    {
        fail(144);
    }
    drop(thread);
}

fn test_rejected_release_quarantine() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let table_frames = table_path(space.root(), LOCAL_BASE);
    if table_frames.len() != 3 {
        fail(170);
    }
    let mut owner = begin_owner(&space, LOCAL_BASE, PAGE, 171);
    let _ = unmap_retiring(&mut space, LOCAL_BASE, &mut owner);
    if owner.detached_len() != 3 {
        fail(172);
    }
    let tables_before = table_retire::quarantined_tables();
    let ranges_before = table_retire::quarantined_ranges();
    let rejected_before = table_retire::rejected_table_identities();
    let Some(pending) = owner.seal() else {
        fail(174);
    };
    frame::test_arm_release_rejection(1);
    let released = match pending.complete() {
        table_retire::TableCompletion::Released(confirmed) => confirmed.release(),
        table_retire::TableCompletion::Failed(quarantined) => {
            frame::test_disarm_release_rejection();
            drop(quarantined);
            fail(175);
        }
    };
    frame::test_disarm_release_rejection();
    let table_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    let range_delta = table_retire::quarantined_ranges().saturating_sub(ranges_before);
    let rejected_delta = table_retire::rejected_table_identities().saturating_sub(rejected_before);
    if released != 2 || table_delta != 1 || range_delta != 1 || rejected_delta != 1 {
        fail(176);
    }
    let mut quarantined_kept = 0usize;
    for table in &table_frames {
        let physical = frame::PhysAddr(table.0);
        if frame::is_table_frame(physical) {
            quarantined_kept = quarantined_kept.saturating_add(1);
            if frame::free_frame(physical) != Err(frame::FreeError::TableOwned) {
                fail(177);
            }
        }
    }
    if quarantined_kept != 1 {
        fail(177);
    }
    free_frame(data);
    drop(space);
    if frame::stats().free_bytes != free_before.saturating_sub(PAGE) {
        fail(178);
    }
    kprintln!("km01: rejected-release-quarantine ok tables={table_delta}");
}

fn detached_owner_with_full_capacity(step: u32) -> (AddressSpace, table_retire::RemovalOwner) {
    let mut space = new_root();
    let pages = 20usize;
    let mut data_frames = Vec::new();
    for index in 0..pages {
        let address =
            LOCAL_BASE.saturating_add((index as u64).saturating_mul(PageSize::Size2M.bytes()));
        let data = alloc_frame();
        map_page(&mut space, address, data);
        data_frames.push(data);
    }
    let span = PageSize::Size2M.bytes().saturating_mul(pages as u64);
    let mut owner = begin_owner(&space, LOCAL_BASE, span, step);
    for index in 0..pages {
        let address =
            LOCAL_BASE.saturating_add((index as u64).saturating_mul(PageSize::Size2M.bytes()));
        let unmapped = unmap_retiring(&mut space, address, &mut owner);
        if let Some(data) = data_frames.get(index) {
            if unmapped.0 != data.0 {
                fail(step.saturating_add(1));
            }
            free_frame(*data);
        }
    }
    if owner.detached_len() != DETACHED_TABLES_CAPACITY {
        fail(step.saturating_add(2));
    }
    (space, owner)
}

fn test_release_rejection_batch_quarantine() {
    let (space, owner) = detached_owner_with_full_capacity(190);
    let Some(pending) = owner.seal() else {
        fail(192);
    };
    let confirmed = match pending.complete() {
        table_retire::TableCompletion::Released(confirmed) => confirmed,
        table_retire::TableCompletion::Failed(quarantined) => {
            drop(quarantined);
            fail(193);
        }
    };
    let tables_before = table_retire::quarantined_tables();
    let ranges_before = table_retire::quarantined_ranges();
    let overflow_before = table_retire::overflow_records();
    let overflow_tables_before = table_retire::overflow_tables();
    frame::test_arm_release_rejection(9);
    let released = confirmed.release();
    frame::test_disarm_release_rejection();
    let tables_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    let ranges_delta = table_retire::quarantined_ranges().saturating_sub(ranges_before);
    let overflow_delta = table_retire::overflow_records().saturating_sub(overflow_before);
    let overflow_tables_delta =
        table_retire::overflow_tables().saturating_sub(overflow_tables_before);
    if released != 7
        || tables_delta != 9
        || ranges_delta != 1
        || overflow_delta != 0
        || overflow_tables_delta != 0
    {
        fail(194);
    }
    drop(space);
    kprintln!("km01: rejection-batch-quarantine ok released=7 rejected=9 tables=9");
}

fn test_release_rejection_batch_overflow() {
    let (space, owner) = detached_owner_with_full_capacity(195);
    let Some(pending) = owner.seal() else {
        fail(197);
    };
    let confirmed = match pending.complete() {
        table_retire::TableCompletion::Released(confirmed) => confirmed,
        table_retire::TableCompletion::Failed(quarantined) => {
            drop(quarantined);
            fail(198);
        }
    };
    let tables_before = table_retire::quarantined_tables();
    let ranges_before = table_retire::quarantined_ranges();
    let overflow_before = table_retire::overflow_records();
    let overflow_tables_before = table_retire::overflow_tables();
    frame::test_arm_release_rejection(9);
    let released = confirmed.release();
    frame::test_disarm_release_rejection();
    let tables_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    let ranges_delta = table_retire::quarantined_ranges().saturating_sub(ranges_before);
    let overflow_delta = table_retire::overflow_records().saturating_sub(overflow_before);
    let overflow_tables_delta =
        table_retire::overflow_tables().saturating_sub(overflow_tables_before);
    if released != 7
        || tables_delta != 9
        || ranges_delta != 1
        || overflow_delta == 0
        || overflow_tables_delta != 9
    {
        fail(199);
    }
    drop(space);
    kprintln!("km01: rejection-batch-overflow ok released=7 rejected=9 tables=9");
}

fn test_concurrent_release_race() {
    // Detached table release: the competing generic free must be serialized behind the
    // table-ownership transition + allocator commit and must not double-free or crash.
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let table_frames = table_path(space.root(), LOCAL_BASE);
    if table_frames.len() != 3 {
        fail(145);
    }
    let mut owner = begin_owner(&space, LOCAL_BASE, PAGE, 146);
    let _ = unmap_retiring(&mut space, LOCAL_BASE, &mut owner);
    let Some(pending) = owner.seal() else {
        fail(147);
    };
    let confirmed = match pending.complete() {
        table_retire::TableCompletion::Released(confirmed) => confirmed,
        table_retire::TableCompletion::Failed(quarantined) => {
            drop(quarantined);
            fail(148);
        }
    };
    let Some(release_target) = table_frames.last() else {
        fail(149);
    };
    let target = frame::PhysAddr(release_target.0);
    let mut released = 0usize;
    run_release_race(target, || released = confirmed.release());
    if released != 3 {
        fail(149);
    }
    free_frame(data);
    drop(space);
    if frame::stats().free_bytes != free_before {
        fail(150);
    }

    // Construction unwind uses the same non-freeable release phase.
    let Some((table, token)) = frame::alloc_zeroed_table_frame() else {
        fail(151);
    };
    let target = table;
    let mut unwound = false;
    run_release_race(target, || {
        unwound = frame::free_unlinked_table_frame(target, token).is_ok();
    });
    if !unwound || frame::is_table_frame(target) {
        fail(152);
    }

    // Table allocation claims construction ownership while the competing generic free is
    // serialized behind the holds lock.
    let mut allocated = None;
    run_release_race(frame::PhysAddr(0), || {
        allocated = frame::alloc_zeroed_table_frame();
    });
    let Some((table, token)) = allocated else {
        fail(185);
    };
    if !frame::is_table_frame(table) || frame::free_unlinked_table_frame(table, token).is_err() {
        fail(186);
    }
    kprintln!("km01: concurrent-release ok");
}

fn test_partial_root_quarantine_freeslot() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let after_map = frame::stats().free_bytes;
    let roots_before = table_retire::quarantined_roots();
    let tables_before = table_retire::quarantined_tables();
    table_retire::test_arm_partial_detach_failure(1);
    drop(space);
    table_retire::test_disarm_partial_detach_failure();
    let roots_delta = table_retire::quarantined_roots().saturating_sub(roots_before);
    let tables_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    if roots_delta != 1 || tables_delta != 4 || frame::stats().free_bytes != after_map {
        fail(153);
    }
    free_frame(data);
    if frame::stats().free_bytes != free_before.saturating_sub(4 * PAGE) {
        fail(154);
    }
    kprintln!("km01: partial-root-quarantine ok tables={tables_delta}");
}

fn test_partial_root_quarantine_overflow() {
    // Fill every fixed root-ledger slot with non-dereferenced records; the partial tree
    // quarantine must take the overflow path without deadlocking on the same mutex.
    let mut index = 0usize;
    while index < table_retire::QUARANTINE_ROOT_SLOTS + 4 {
        table_retire::quarantine_root(
            PhysAddr(
                0x0000_0000_1000_0000u64.saturating_add(
                    u64::try_from(index)
                        .unwrap_or(u64::MAX)
                        .saturating_add(1)
                        .saturating_mul(PAGE),
                ),
            ),
            0,
        );
        index = index.saturating_add(1);
    }
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let after_map = frame::stats().free_bytes;
    let roots_before = table_retire::quarantined_roots();
    let tables_before = table_retire::quarantined_tables();
    let overflow_roots_before = table_retire::overflow_roots();
    table_retire::test_arm_partial_detach_failure(1);
    drop(space);
    table_retire::test_disarm_partial_detach_failure();
    let roots_delta = table_retire::quarantined_roots().saturating_sub(roots_before);
    let tables_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    let overflow_roots = table_retire::overflow_roots().saturating_sub(overflow_roots_before);
    if roots_delta != 1
        || tables_delta != 4
        || overflow_roots == 0
        || frame::stats().free_bytes != after_map
    {
        fail(155);
    }
    free_frame(data);
    if frame::stats().free_bytes != free_before.saturating_sub(4 * PAGE) {
        fail(156);
    }
    kprintln!("km01: partial-root-overflow ok tables={tables_delta}");
}

fn test_refused_root_teardown() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let root = space.root();
    let incarnation = space.root_incarnation();
    let table_frames = table_path(root, LOCAL_BASE);
    if table_frames.len() != 3 {
        fail(165);
    }
    if ROOT_LIFECYCLE
        .begin_retirement(root.0, incarnation)
        .is_err()
    {
        fail(166);
    }
    let refused_before = table_retire::refused_root_teardowns();
    let roots_before = table_retire::quarantined_roots();
    let tables_before = table_retire::quarantined_tables();
    drop(space);
    if table_retire::refused_root_teardowns().saturating_sub(refused_before) != 1
        || table_retire::quarantined_roots().saturating_sub(roots_before) != 1
        || table_retire::quarantined_tables().saturating_sub(tables_before) != 0
    {
        fail(167);
    }
    for table in core::iter::once(&root).chain(table_frames.iter()) {
        let physical = frame::PhysAddr(table.0);
        if !frame::is_table_frame(physical)
            || frame::free_frame(physical) != Err(frame::FreeError::TableOwned)
        {
            fail(168);
        }
    }
    free_frame(data);
    if frame::stats().free_bytes != free_before.saturating_sub(4 * PAGE) {
        fail(169);
    }
    kprintln!("km01: refused-teardown ok tables=0");
}

fn test_owner_rejects_foreign_address_space() {
    let free_before = frame::stats().free_bytes;
    let mut space_a = new_root();
    let mut space_b = new_root();
    let data_a = alloc_frame();
    let data_b = alloc_frame();
    map_page(&mut space_a, LOCAL_BASE, data_a);
    let foreign_address = LOCAL_BASE.saturating_add(2u64.saturating_mul(PageSize::Size2M.bytes()));
    map_page(&mut space_b, foreign_address, data_b);
    let mut owner = begin_owner(&space_a, LOCAL_BASE, PAGE, 179);
    let Some(foreign_virt) = VirtAddr::new(foreign_address) else {
        fail(180);
    };
    let abandoned_before = table_retire::abandoned_table_retirements();
    if owner.unmap_page(&mut space_b, foreign_virt) != Err(MapError::RemovalBinding)
        || !owner.is_failed()
        || owner.detached_len() != 0
    {
        fail(181);
    }
    if translate(&mut space_b, foreign_address).is_none() {
        fail(182);
    }
    let guard = owner.abandon();
    drop(guard);
    if table_retire::abandoned_table_retirements().saturating_sub(abandoned_before) != 1 {
        fail(183);
    }
    free_frame(data_a);
    free_frame(data_b);
    drop(space_a);
    drop(space_b);
    if frame::stats().free_bytes != free_before {
        fail(184);
    }
    kprintln!("km01: owner-foreign-binding ok");
}

fn test_failed_owner_cannot_seal() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let table_frames = table_path(space.root(), LOCAL_BASE);
    if table_frames.len() != 3 {
        fail(157);
    }
    let tables_before = table_retire::quarantined_tables();
    let abandoned_before = table_retire::abandoned_table_retirements();
    let mut owner = begin_owner(&space, LOCAL_BASE, 2 * PAGE, 158);
    let Some(virt) = VirtAddr::new(LOCAL_BASE) else {
        fail(159);
    };
    let result = owner.unmap_range(&mut space, virt, 2 * PAGE);
    if !matches!(result, Err(MapError::NotMapped))
        || owner.detached_len() != 3
        || !owner.is_failed()
    {
        fail(160);
    }
    if owner.seal().is_some() {
        fail(161);
    }
    let tables_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    let abandoned_delta =
        table_retire::abandoned_table_retirements().saturating_sub(abandoned_before);
    if tables_delta != 3 || abandoned_delta != 1 {
        fail(162);
    }
    for table in &table_frames {
        let physical = frame::PhysAddr(table.0);
        if !frame::is_table_frame(physical)
            || frame::free_frame(physical) != Err(frame::FreeError::TableOwned)
        {
            fail(163);
        }
    }
    free_frame(data);
    drop(space);
    if frame::stats().free_bytes != free_before.saturating_sub(3 * PAGE) {
        fail(164);
    }
    kprintln!("km01: failed-seal-quarantine ok tables={tables_delta}");
}

fn test_allocator_boundary() {
    let free_before = frame::stats().free_bytes;
    let mut space = new_root();
    let root_frame = frame::PhysAddr(space.root().0);
    if frame::free_frame(root_frame) != Err(frame::FreeError::TableOwned) {
        fail(90);
    }
    let probe = alloc_frame();
    let mixed_probe = alloc_frame();
    let mixed = [mixed_probe, root_frame];
    if frame::free_batch(&mixed).freed != 1 {
        fail(92);
    }
    // Loader reclaim walks skip table-owned frames.
    let before_range = frame::stats().free_bytes;
    if frame::free_range(root_frame.0, PAGE) != 0 || frame::stats().free_bytes != before_range {
        fail(98);
    }
    if !frame::is_table_frame(root_frame) {
        fail(95);
    }

    // A construction frame is confined: generic free rejects it, and only its exclusive token
    // can unwind it.
    let Some((table, token)) = frame::alloc_zeroed_table_frame() else {
        fail(94);
    };
    if frame::free_frame(table) != Err(frame::FreeError::TableOwned) {
        fail(99);
    }
    if !frame::is_table_frame(table) || frame::free_unlinked_table_frame(table, token).is_err() {
        fail(96);
    }
    if frame::is_table_frame(table) {
        fail(97);
    }

    // Detached table addresses are not release authority even if a caller copies them.
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let table_frames = table_path(space.root(), LOCAL_BASE);
    if table_frames.len() != 3 {
        fail(100);
    }
    // Once published, root and child frames reject generic release and foreign construction
    // tokens cannot roll them back, admit them, or unwind them.
    let published_tables: Vec<frame::PhysAddr> = core::iter::once(root_frame)
        .chain(
            table_frames
                .iter()
                .map(|physical| frame::PhysAddr(physical.0)),
        )
        .collect();
    for physical in &published_tables {
        if !frame::is_table_frame(*physical)
            || frame::free_frame(*physical) != Err(frame::FreeError::TableOwned)
        {
            fail(110);
        }
        let Some((scratch, token)) = frame::alloc_zeroed_table_frame() else {
            fail(111);
        };
        match frame::rollback_admitted_frame(*physical, token) {
            Err((failed, token)) if failed == *physical => {
                if frame::free_unlinked_table_frame(scratch, token).is_err() {
                    fail(112);
                }
            }
            _ => fail(112),
        }
        let Some((scratch, token)) = frame::alloc_zeroed_table_frame() else {
            fail(113);
        };
        match frame::admit_table_frame(*physical, token) {
            Err((failed, token)) if failed == *physical => {
                if frame::free_unlinked_table_frame(scratch, token).is_err() {
                    fail(114);
                }
            }
            _ => fail(114),
        }
        let Some((scratch, token)) = frame::alloc_zeroed_table_frame() else {
            fail(115);
        };
        match frame::free_unlinked_table_frame(*physical, token) {
            Err((frame::FreeError::TableOwned, token)) => {
                if frame::free_unlinked_table_frame(scratch, token).is_err() {
                    fail(116);
                }
            }
            _ => fail(117),
        }
    }
    let mut owner = begin_owner(&space, LOCAL_BASE, PAGE, 101);
    let _ = unmap_retiring(&mut space, LOCAL_BASE, &mut owner);
    if owner.detached_len() != 3 {
        fail(101);
    }
    for table in &table_frames {
        let detached_frame = frame::PhysAddr(table.0);
        if !frame::is_table_frame(detached_frame)
            || frame::free_frame(detached_frame) != Err(frame::FreeError::TableOwned)
        {
            fail(102);
        }
        let table_batch = [detached_frame; 1];
        let rejected_batch = frame::free_batch(&table_batch);
        if rejected_batch.freed != 0 || rejected_batch.rejected.len() != 1 {
            fail(103);
        }
        let before_detached_range = frame::stats().free_bytes;
        if frame::free_range(table.0, PAGE) != 0
            || frame::stats().free_bytes != before_detached_range
        {
            fail(104);
        }
        let Some((scratch, token)) = frame::alloc_zeroed_table_frame() else {
            fail(118);
        };
        match frame::free_unlinked_table_frame(detached_frame, token) {
            Err((frame::FreeError::TableOwned, token)) => {
                if frame::free_unlinked_table_frame(scratch, token).is_err() {
                    fail(105);
                }
            }
            _ => fail(105),
        }
        let Some((scratch, token)) = frame::alloc_zeroed_table_frame() else {
            fail(119);
        };
        match frame::rollback_admitted_frame(detached_frame, token) {
            Err((failed, token)) if failed == detached_frame => {
                if frame::free_unlinked_table_frame(scratch, token).is_err() {
                    fail(120);
                }
            }
            _ => fail(121),
        }
        let Some((scratch, token)) = frame::alloc_zeroed_table_frame() else {
            fail(122);
        };
        match frame::admit_table_frame(detached_frame, token) {
            Err((failed, token)) if failed == detached_frame => {
                if frame::free_unlinked_table_frame(scratch, token).is_err() {
                    fail(123);
                }
            }
            _ => fail(124),
        }
    }
    let Some(pending) = owner.seal() else {
        fail(106);
    };
    let released = match pending.complete() {
        table_retire::TableCompletion::Released(confirmed) => confirmed.release(),
        table_retire::TableCompletion::Failed(quarantined) => {
            drop(quarantined);
            fail(107);
        }
    };
    if released != 3 {
        fail(108);
    }
    free_frame(probe);
    free_frame(data);
    drop(space);
    if frame::stats().free_bytes != free_before {
        fail(109);
    }
    kprintln!("km01: allocator-boundary ok");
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

fn target_read_pair() -> bool {
    let checks = [
        (
            TARGET_ACCESS_VA_A.load(Ordering::Acquire),
            TARGET_ACCESS_VALUE_A.load(Ordering::Acquire),
        ),
        (
            TARGET_ACCESS_VA_B.load(Ordering::Acquire),
            TARGET_ACCESS_VALUE_B.load(Ordering::Acquire),
        ),
    ];
    for (address, expected) in checks {
        let Ok(slice) = UserSlice::new(address, 4) else {
            return false;
        };
        let mut bytes = [0u8; 4];
        if copy_from_user(&mut bytes, slice).is_err() || u32::from_ne_bytes(bytes) != expected {
            return false;
        }
    }
    true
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
    #[cfg(target_arch = "aarch64")]
    let mut active_irq_flags: Option<u64> = None;
    let mut served_phase = TARGET_PHASE_IDLE;
    while !TARGET_STOP.load(Ordering::Acquire) {
        #[cfg(target_arch = "x86_64")]
        {
            let cpu = smp::percpu::this_cpu();
            if smp::shootdown::test_nested_delivery_armed(cpu)
                && !smp::shootdown::test_nested_delivery_observed()
            {
                // Let the fixed IPI enter, then keep IF enabled until the fallback NMI has nested
                // and the outer handler has finished. NMI delivery does not depend on this STI.
                // SAFETY: STI is ring-0 and admits the armed fixed delivery; the matching CLI
                // below restores this test target's parked interrupt-masked state.
                unsafe {
                    core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
                }
                while !smp::shootdown::test_nested_delivery_observed() {
                    core::hint::spin_loop();
                }
                // SAFETY: CLI is ring-0 and restores the parked interrupt-masked state after the
                // armed delivery and its nested handler, if any, have completed.
                unsafe {
                    core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
                }
            }
            if smp::shootdown::test_cross_request_delivery_armed(cpu)
                && !smp::shootdown::test_cross_request_delivery_observed()
            {
                // Admit A's fixed handler and keep IF enabled through A's NMI, B's publication,
                // the resumed outer handler, and B's own completed delivery.
                // SAFETY: STI is ring-0 and the matching CLI below restores the parked state only
                // after every armed cross-request delivery has completed.
                unsafe {
                    core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
                }
                while !smp::shootdown::test_cross_request_delivery_observed() {
                    core::hint::spin_loop();
                }
                // SAFETY: CLI is ring-0 and restores the parked interrupt-masked state after the
                // outer fixed handler and both requests' completing handlers have exited.
                unsafe {
                    core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
                }
            }
            if smp::shootdown::test_publication_pause_reached()
                && !smp::shootdown::test_publication_delivery_observed()
            {
                // Release the older fixed IPI while the shooter is paused at request publication.
                // SAFETY: STI is ring-0 and admits the armed fixed delivery; the matching CLI
                // below restores this test target's parked interrupt-masked state.
                unsafe {
                    core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
                }
                while !smp::shootdown::test_publication_delivery_observed() {
                    core::hint::spin_loop();
                }
                // SAFETY: CLI is ring-0 and restores the parked interrupt-masked state after the
                // armed delivery and its nested handler, if any, have completed.
                unsafe {
                    core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
                }
            }
        }
        if !TARGET_ACTIVE_ARM.load(Ordering::Acquire) {
            core::hint::spin_loop();
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if active_irq_flags.is_none() {
            // Keep the fixture reader on this CPU across both coordinated phases so a timer
            // preemption cannot clear the test handoff gate before the retirement read ack.
            active_irq_flags = Some(crate::sync::disable_interrupts());
            TARGET_READER_READY.store(true, Ordering::Release);
        }
        #[cfg(target_arch = "x86_64")]
        TARGET_READER_READY.store(true, Ordering::Release);
        let phase = TARGET_ACCESS_PHASE.load(Ordering::Acquire);
        if phase == TARGET_PHASE_RETIRE && served_phase != phase {
            let incarnation = RootIncarnation::from_raw(TARGET_INCARNATION.load(Ordering::Acquire));
            if ROOT_LIFECYCLE.is_retiring(incarnation) {
                if !target_read_pair() {
                    TARGET_ACCESS_FAILED.store(true, Ordering::Release);
                }
                TARGET_PHASE1_ACK.store(true, Ordering::Release);
                // Release the destruction gate only after the fresh retirement-phase read pair
                // has completed while the root is still current on this CPU.
                ROOT_LIFECYCLE.end_handoff(smp::percpu::this_cpu());
                served_phase = phase;
            }
        } else if phase == TARGET_PHASE_POST_DROP && served_phase != phase {
            if !target_read_pair() {
                TARGET_ACCESS_FAILED.store(true, Ordering::Release);
            }
            TARGET_PHASE2_ACK.store(true, Ordering::Release);
            served_phase = phase;
        } else {
            core::hint::spin_loop();
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(flags) = active_irq_flags {
        crate::sync::restore_interrupts(flags);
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
    TARGET_ACTIVE_ARM.store(false, Ordering::Release);
    TARGET_READER_READY.store(false, Ordering::Release);
    TARGET_ACCESS_FAILED.store(false, Ordering::Release);
    TARGET_PHASE1_ACK.store(false, Ordering::Release);
    TARGET_PHASE2_ACK.store(false, Ordering::Release);
    TARGET_ACCESS_PHASE.store(TARGET_PHASE_IDLE, Ordering::Release);
    TARGET_INCARNATION.store(incarnation.raw(), Ordering::Release);
    let thread = match super::selftest_roots::spawn_on_root(
        1,
        "km01-root",
        root_target,
        root,
        incarnation,
    ) {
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

fn translate_user_space(space: &mut UserAddressSpace, address: u64) -> Option<PhysAddr> {
    let virt = VirtAddr::new(address)?;
    let mut mapper = space.mapper().ok()?;
    mapper.translate(virt).map(|(physical, _, _)| physical)
}

fn translate_user_space_flags(
    space: &mut UserAddressSpace,
    address: u64,
) -> Option<(PhysAddr, PageFlags)> {
    let virt = VirtAddr::new(address)?;
    let mut mapper = space.mapper().ok()?;
    mapper
        .translate(virt)
        .map(|(physical, flags, _)| (physical, flags))
}

fn test_exception_ownership() {
    let rw = (prot::READ | prot::WRITE) as u8;
    // Reservation failure must leave every mapped leaf, table frame and owner untouched before
    // any mutation; the retry succeeds without manual cleanup.
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err() {
        fail(300);
    }
    let root = space.root().0;
    let Some(data) = translate_user_space(&mut space, USER_BASE) else {
        fail(301);
    };
    let table_frames = table_path(PhysAddr(root), USER_BASE);
    if table_frames.len() != 3 {
        fail(302);
    }
    let mapped_free = frame::stats().free_bytes;
    let tables_before = uspace::quarantined_tables();
    let roots_before = uspace::quarantined_roots();
    let rejected_before = table_retire::rejected_table_identities();
    let vmas_before = space.vmas().len();
    let side_tables_before = space.test_side_table_lengths();
    for index in 1..=6u64 {
        uspace::test_arm_retirement_reservation_failure_at(index);
        match space.unmap(USER_BASE, PAGE) {
            Err(Errno::ENOMEM) => {}
            _ => {
                uspace::test_disarm_retirement_reservation_failure();
                fail(303);
            }
        }
        uspace::test_disarm_retirement_reservation_failure();
        if translate_user_space(&mut space, USER_BASE) != Some(data)
            || frame::stats().free_bytes != mapped_free
            || uspace::quarantined_tables() != tables_before
            || uspace::quarantined_roots() != roots_before
            || table_retire::rejected_table_identities() != rejected_before
            || space.vmas().len() != vmas_before
            || space.test_side_table_lengths() != side_tables_before
        {
            fail(304);
        }
        for table in core::iter::once(&PhysAddr(root)).chain(table_frames.iter()) {
            let physical = frame::PhysAddr(table.0);
            if !frame::is_table_frame(physical)
                || frame::free_frame(physical) != Err(frame::FreeError::TableOwned)
            {
                fail(305);
            }
        }
    }
    let deferred = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(306),
    };
    if !deferred.finish() || translate_user_space(&mut space, USER_BASE).is_some() {
        fail(307);
    }
    drop(space);
    let quarantined_frames_before = table_retire::quarantined_frames();
    let rejected_frames_before = table_retire::rejected_frame_identities();
    let mut rejected_frames = frame::RejectedFrameBatch::new();
    if !rejected_frames.push(
        frame::PhysAddr(1),
        frame::FrameRejectionKind::NotAllocated(frame::FreeError::OutOfRange),
    ) {
        fail(309);
    }
    table_retire::quarantine_rejected_frames(rejected_frames);
    if table_retire::rejected_frame_identities().saturating_sub(rejected_frames_before) != 1
        || table_retire::quarantined_frames() != quarantined_frames_before
    {
        fail(309);
    }
    kprintln!("km01: reservation-preflight ok");

    // Unreadable subtree: the walker must not report complete and must retain the root, every
    // concealed table frame and the payload in quarantine accounting.
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let root = space.root();
    let table_frames = table_path(root, LOCAL_BASE);
    if table_frames.len() != 3 {
        fail(310);
    }
    let Some(first_table) = table_frames.first() else {
        fail(310);
    };
    let after_map = frame::stats().free_bytes;
    let roots_before = table_retire::quarantined_roots();
    let tables_before = table_retire::quarantined_tables();
    let incomplete_before = table_retire::incomplete_root_counts();
    paging::test_arm_table_read_failure(PhysAddr(first_table.0));
    drop(space);
    paging::test_disarm_table_read_failure();
    let roots_delta = table_retire::quarantined_roots().saturating_sub(roots_before);
    let tables_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    if roots_delta != 1
        || tables_delta != 2
        || frame::stats().free_bytes != after_map
        || !table_retire::quarantined_table_contains(root)
        || table_retire::quarantined_root_complete(root) != Some(false)
        || table_retire::incomplete_root_counts() != incomplete_before.saturating_add(1)
    {
        fail(311);
    }
    for table in core::iter::once(&root).chain(table_frames.iter()) {
        let physical = frame::PhysAddr(table.0);
        if !frame::is_table_frame(physical)
            || frame::free_frame(physical) != Err(frame::FreeError::TableOwned)
        {
            fail(312);
        }
    }
    free_frame(data);
    kprintln!("km01: unreadable-subtree-quarantine ok tables={tables_delta}");

    // Unlink failure after one descendant was already accepted: the descendant identity stays in
    // the quarantine record and the remaining attached tree is counted exactly, with no restore
    // write and no released frame.
    let mut space = new_root();
    let data = alloc_frame();
    map_page(&mut space, LOCAL_BASE, data);
    let root = space.root();
    let table_frames = table_path(root, LOCAL_BASE);
    if table_frames.len() != 3 {
        fail(320);
    }
    let (Some(first_table), Some(detached_table)) = (table_frames.first(), table_frames.get(2))
    else {
        fail(320);
    };
    let after_map = frame::stats().free_bytes;
    let roots_before = table_retire::quarantined_roots();
    let tables_before = table_retire::quarantined_tables();
    let detached_leaf = PhysAddr(detached_table.0);
    paging::test_arm_detach_unlink_failure(PhysAddr(first_table.0));
    drop(space);
    paging::test_disarm_detach_unlink_failure();
    let roots_delta = table_retire::quarantined_roots().saturating_sub(roots_before);
    let tables_delta = table_retire::quarantined_tables().saturating_sub(tables_before);
    if roots_delta != 1
        || tables_delta != 4
        || frame::stats().free_bytes != after_map
        || !table_retire::quarantined_table_contains(detached_leaf)
    {
        fail(321);
    }
    for table in core::iter::once(&root).chain(table_frames.iter()) {
        let physical = frame::PhysAddr(table.0);
        if !frame::is_table_frame(physical)
            || frame::free_frame(physical) != Err(frame::FreeError::TableOwned)
        {
            fail(322);
        }
    }
    free_frame(data);
    kprintln!("km01: unlink-failure-quarantine ok tables={tables_delta}");
}

fn filled_sparse_object(pages: u64, step: u32) -> MemShared<MemObject> {
    let kernel = match sched::kernel_process() {
        Some(process) => process,
        None => fail(step),
    };
    let object = match MemObject::new_paged(pages, &kernel) {
        Ok(object) => object,
        Err(_) => fail(step.saturating_add(1)),
    };
    let mut page = 0u64;
    while page < pages {
        let fill = match FillFrame::new() {
            Ok(fill) => fill,
            Err(_) => fail(step.saturating_add(2)),
        };
        if object.supply_frame(page, fill, None).is_err() {
            fail(step.saturating_add(3));
        }
        page = page.saturating_add(1);
    }
    object
}

fn test_review_exception_paths() {
    let rw = (prot::READ | prot::WRITE) as u8;

    // Fresh-map rollback failure through the production anonymous mapping path. Page 0 remains
    // mapped and must stay owned by a durable quarantine record; the never-installed frame is
    // released, the pre-existing page 1 leaf is untouched, and the unresolved prefix stays
    // reserved so no new owner can acquire it.
    let mut space = user_space();
    let pre = alloc_frame();
    let Some(page1_virt) = VirtAddr::new(USER_BASE + PAGE) else {
        fail(400);
    };
    {
        let mut mapper = match space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(400),
        };
        if mapper
            .map(
                page1_virt,
                PhysAddr(pre.0),
                PageFlags::user_rw(),
                PageSize::Size4K,
            )
            .is_err()
        {
            fail(400);
        }
    }
    let root = space.root().0;
    let path = table_path(PhysAddr(root), USER_BASE + PAGE);
    let Some(leaf) = path.last() else {
        fail(401);
    };
    let free_before = frame::stats().free_bytes;
    let quarantined_before = table_retire::quarantined_frames();
    paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), 5);
    let result = space.map_anonymous(USER_BASE, 2 * PAGE, rw);
    paging::test_disarm_table_read_failure();
    if result != Err(Errno::EIO)
        || space.vmas().find(USER_BASE).is_none()
        || space.vmas().find(USER_BASE + PAGE).is_some()
    {
        fail(402);
    }
    let Some(page0) = translate_user_space(&mut space, USER_BASE) else {
        fail(403);
    };
    let Some(page1) = translate_user_space(&mut space, USER_BASE + PAGE) else {
        fail(403);
    };
    if page1.0 != pre.0
        || page0.0 == pre.0
        || frame::stats().free_bytes != free_before.saturating_sub(PAGE)
        || table_retire::quarantined_frames() != quarantined_before.saturating_add(1)
        || table_retire::rejected_frame_disposition(PhysAddr(page0.0))
            != Some(frame::FrameRejectionKind::Retained)
    {
        fail(404);
    }
    drop(space);
    if frame::free_frame(pre).is_err() {
        fail(405);
    }
    kprintln!("km01: rollback-incomplete-containment ok");

    // Partial clear + later failed clear + pre-existing slot: the successfully cleared frame and
    // never-installed frame are released, the unresolved frame is quarantined, and the
    // pre-existing leaf is neither claimed nor freed by the failed transaction.
    let mut space = user_space();
    let pre = alloc_frame();
    let Some(page2_virt) = VirtAddr::new(USER_BASE + 2 * PAGE) else {
        fail(406);
    };
    {
        let mut mapper = match space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(406),
        };
        if mapper
            .map(
                page2_virt,
                PhysAddr(pre.0),
                PageFlags::user_rw(),
                PageSize::Size4K,
            )
            .is_err()
        {
            fail(406);
        }
    }
    let root = space.root().0;
    let path = table_path(PhysAddr(root), USER_BASE + 2 * PAGE);
    let Some(leaf) = path.last() else {
        fail(406);
    };
    let free_before = frame::stats().free_bytes;
    let quarantined_before = table_retire::quarantined_frames();
    paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), 10);
    let result = space.map_anonymous(USER_BASE, 3 * PAGE, rw);
    paging::test_disarm_table_read_failure();
    if result != Err(Errno::EIO)
        || space.vmas().find(USER_BASE).is_none()
        || space.vmas().find(USER_BASE + PAGE).is_none()
        || space.vmas().find(USER_BASE + 2 * PAGE).is_some()
    {
        fail(407);
    }
    let Some(page1) = translate_user_space(&mut space, USER_BASE + PAGE) else {
        fail(408);
    };
    if translate_user_space(&mut space, USER_BASE).is_some()
        || page1.0 == pre.0
        || translate_user_space(&mut space, USER_BASE + 2 * PAGE).map(|p| p.0) != Some(pre.0)
        || frame::stats().free_bytes != free_before.saturating_sub(PAGE)
        || table_retire::quarantined_frames() != quarantined_before.saturating_add(1)
        || table_retire::rejected_frame_disposition(PhysAddr(page1.0))
            != Some(frame::FrameRejectionKind::Retained)
    {
        fail(409);
    }
    drop(space);
    if frame::free_frame(pre).is_err() {
        fail(416);
    }
    kprintln!("km01: rollback-partial-reconcile ok");

    // Unmap retires uncertainty before mutation: an unreadable table path returns EIO and leaves
    // the mapping, VMA, payload and quarantine accounting unchanged; retry succeeds.
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err() {
        fail(410);
    }
    let Some(data) = translate_user_space(&mut space, USER_BASE) else {
        fail(411);
    };
    let root = space.root().0;
    let path = table_path(PhysAddr(root), USER_BASE);
    let Some(first_table) = path.first() else {
        fail(411);
    };
    let free_before = frame::stats().free_bytes;
    let roots_before = uspace::quarantined_roots();
    let tables_before = uspace::quarantined_tables();
    let spaces_before = uspace::quarantined_spaces();
    paging::test_arm_table_read_failure(PhysAddr(first_table.0));
    match space.unmap(USER_BASE, PAGE) {
        Err(Errno::EIO) => {}
        _ => {
            paging::test_disarm_table_read_failure();
            fail(412);
        }
    }
    paging::test_disarm_table_read_failure();
    if translate_user_space(&mut space, USER_BASE) != Some(data)
        || frame::stats().free_bytes != free_before
        || uspace::quarantined_roots() != roots_before
        || uspace::quarantined_tables() != tables_before
        || uspace::quarantined_spaces() != spaces_before
        || space.vmas().find(USER_BASE).is_none()
    {
        fail(413);
    }
    let deferred = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(414),
    };
    if !deferred.finish() {
        fail(414);
    }
    drop(space);
    kprintln!("km01: unmap-unreadable ok");

    // Production UserAddressSpace destruction: page 0 is safely cleared/freed, then an
    // unreadable intermediate table on a separate top-level branch stops the walk. The complete
    // owner is terminally contained with page 1 still mapped and its payload retained.
    let va0 = USER_BASE;
    let va1 = USER_BASE.saturating_add(PageSize::Size1G.bytes().saturating_mul(512));
    let mut space = user_space();
    if space.map_anonymous(va0, PAGE, rw).is_err() || space.map_anonymous(va1, PAGE, rw).is_err() {
        fail(420);
    }
    let root = space.root();
    let Some(data0) = translate_user_space(&mut space, va0) else {
        fail(421);
    };
    let Some(data1) = translate_user_space(&mut space, va1) else {
        fail(421);
    };
    let path1 = table_path(root, va1);
    let Some(unreadable1) = path1.get(1) else {
        fail(422);
    };
    let free_before = frame::stats().free_bytes;
    let roots_before = table_retire::quarantined_roots();
    let spaces_before = uspace::quarantined_spaces();
    let incomplete_before = table_retire::incomplete_root_counts();
    paging::test_arm_table_read_failure(PhysAddr(unreadable1.0));
    drop(space);
    paging::test_disarm_table_read_failure();
    if uspace::quarantined_spaces() != spaces_before.saturating_add(1)
        || table_retire::quarantined_roots() != roots_before.saturating_add(1)
        || frame::stats().free_bytes != free_before.saturating_add(PAGE)
        || table_retire::quarantined_root_complete(root) != Some(false)
        || table_retire::incomplete_root_counts() <= incomplete_before
        || paging::translate_user_root_leaf(root.0, va0).is_some()
        || paging::translate_user_root_leaf(root.0, va1).map(|(physical, _, _)| physical.0)
            != Some(data1.0)
    {
        fail(423);
    }
    let _ = data0;
    for table in core::iter::once(&root).chain(path1.iter()) {
        if !frame::is_table_frame(frame::PhysAddr(table.0)) {
            fail(424);
        }
    }
    kprintln!("km01: teardown-unreadable ok spaces=1");

    // Production backing shrink with an earlier successful removal followed by an unreadable
    // mapping: abort truncation, restore logical size and keep both object frames alive.
    let target = match process::new_empty_process() {
        Ok(process) => process,
        Err(_) => fail(430),
    };
    let sparse = filled_sparse_object(2, 431);
    let va0 = USER_BASE;
    let va1 = USER_BASE.saturating_add(PageSize::Size2M.bytes());
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(432);
        };
        if space
            .map_memobj(va0, PAGE, 0, rw, rw, sparse.clone(), true, None)
            .is_err()
            || space
                .map_memobj(va1, PAGE, PAGE, rw, rw, sparse.clone(), true, None)
                .is_err()
        {
            fail(433);
        }
    }
    uspace::note_mem_alias(target.id, sparse.id(), va0, PAGE);
    uspace::note_mem_alias(target.id, sparse.id(), va1, PAGE);
    process::register_pid(&target);
    let (root, data0, data1, path1) = {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(434);
        };
        let root = space.root();
        let Some(data0) = translate_user_space(space, va0) else {
            fail(434);
        };
        let Some(data1) = translate_user_space(space, va1) else {
            fail(434);
        };
        let path1 = table_path(root, va1);
        (root, data0, data1, path1)
    };
    let Some(leaf1) = path1.last() else {
        fail(435);
    };
    let old_size = sparse.content_size();
    let free_before = frame::stats().free_bytes;
    let tables_before = uspace::quarantined_tables();
    let ranges_before = uspace::quarantined_ranges();
    let spaces_before = uspace::quarantined_spaces();
    paging::test_arm_table_read_failure(PhysAddr(leaf1.0));
    let result = uspace::revoke_backing_pages(&sparse, 0);
    paging::test_disarm_table_read_failure();
    if result != Err(Errno::EIO)
        || sparse.content_size() != old_size
        || sparse.frame_at(0) != Some(data0.0)
        || sparse.frame_at(1) != Some(data1.0)
        || frame::stats().free_bytes != free_before
        || uspace::quarantined_tables() <= tables_before
        || uspace::quarantined_ranges() <= ranges_before
        || uspace::quarantined_spaces() != spaces_before
        || paging::translate_user_root_leaf(root.0, va0).is_some()
        || paging::translate_user_root_leaf(root.0, va1).map(|(physical, _, _)| physical.0)
            != Some(data1.0)
    {
        fail(436);
    }
    uspace::remove_mem_alias_range(target.id, va0, va0.saturating_add(PAGE));
    uspace::remove_mem_alias_range(target.id, va1, va1.saturating_add(PAGE));
    process::unregister_pid(target.id);
    drop(target);
    drop(sparse);
    kprintln!("km01: revoke-unreadable ok");

    // Individual reservation failures for revocation leave logical size, object frame, PTE and
    // allocator accounting unchanged; retry succeeds.
    let target = match process::new_empty_process() {
        Ok(process) => process,
        Err(_) => fail(440),
    };
    let sparse = filled_sparse_object(1, 440);
    let va = USER_BASE.saturating_add(PageSize::Size2M.bytes().saturating_mul(4));
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(441);
        };
        if space
            .map_memobj(va, PAGE, 0, rw, rw, sparse.clone(), true, None)
            .is_err()
        {
            fail(441);
        }
    }
    uspace::note_mem_alias(target.id, sparse.id(), va, PAGE);
    process::register_pid(&target);
    let (root, data) = {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(442);
        };
        let root = space.root();
        let Some(data) = translate_user_space(space, va) else {
            fail(442);
        };
        (root, data)
    };
    let old_size = sparse.content_size();
    let free_before = frame::stats().free_bytes;
    for index in 1..=3u64 {
        uspace::test_arm_retirement_reservation_failure_at(index);
        let result = uspace::revoke_backing_pages(&sparse, 0);
        uspace::test_disarm_retirement_reservation_failure();
        if result != Err(Errno::ENOMEM)
            || sparse.content_size() != old_size
            || sparse.frame_at(0) != Some(data.0)
            || frame::stats().free_bytes != free_before
            || paging::translate_user_root_leaf(root.0, va).map(|(physical, _, _)| physical.0)
                != Some(data.0)
        {
            fail(443);
        }
    }
    if uspace::revoke_backing_pages(&sparse, 0) != Ok(())
        || sparse.frame_at(0).is_some()
        || paging::translate_user_root_leaf(root.0, va).is_some()
    {
        fail(444);
    }
    uspace::remove_mem_alias_range(target.id, va, va.saturating_add(PAGE));
    process::unregister_pid(target.id);
    drop(target);
    drop(sparse);
    kprintln!("km01: revoke-reservation ok");

    // Non-final split with side-table tails after PTE mutation must allocate nothing.
    let mut space = user_space();
    let object_a = match MemObject::new(3) {
        Ok(object) => object,
        Err(_) => fail(450),
    };
    let object_b = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(450),
    };
    if space
        .map_memobj(USER_BASE, 3 * PAGE, 0, rw, rw, object_a, true, None)
        .is_err()
        || space
            .map_memobj(USER_BASE + 4 * PAGE, PAGE, 0, rw, rw, object_b, true, None)
            .is_err()
    {
        fail(451);
    }
    space.set_inherit(
        USER_BASE,
        3 * PAGE,
        MapInherit::Inherit,
        InheritIdentity::default(),
    );
    space.set_inherit(
        USER_BASE + 4 * PAGE,
        PAGE,
        MapInherit::Inherit,
        InheritIdentity::default(),
    );
    space.test_seed_mmio_span(USER_BASE, 3 * PAGE);
    space.test_seed_mmio_span(USER_BASE + 4 * PAGE, PAGE);
    space.test_seed_dma_span(USER_BASE, 3 * PAGE);
    space.test_seed_dma_span(USER_BASE + 4 * PAGE, PAGE);
    let side_before = space.test_side_table_lengths();
    uspace::test_arm_post_mutation_allocation_guard();
    let deferred = match space.unmap(USER_BASE + PAGE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => {
            uspace::test_disarm_post_mutation_allocation_guard();
            fail(452);
        }
    };
    let allocations = uspace::test_last_post_mutation_allocations();
    uspace::test_disarm_post_mutation_allocation_guard();
    if allocations != 0 || !deferred.finish() {
        fail(453);
    }
    let side_after = space.test_side_table_lengths();
    if space.vmas().find(USER_BASE).is_none()
        || space.vmas().find(USER_BASE + PAGE).is_some()
        || space.vmas().find(USER_BASE + 2 * PAGE).is_none()
        || space.vmas().find(USER_BASE + 4 * PAGE).is_none()
        || space.object_at(USER_BASE).is_none()
        || space.object_at(USER_BASE + PAGE).is_some()
        || space.object_at(USER_BASE + 2 * PAGE).is_none()
        || space.object_at(USER_BASE + 4 * PAGE).is_none()
        || side_after
            != (
                side_before.0.saturating_add(1),
                side_before.1.saturating_add(1),
                side_before.2.saturating_add(1),
                side_before.3.saturating_add(1),
            )
    {
        fail(454);
    }
    drop(space);
    kprintln!("km01: post-mutation-alloc ok allocs=0");
}

fn test_rejection_overflow_identities() {
    let table_base = 0x0000_0000_3000_0000u64;
    let table_entries = [
        (0u64, frame::FrameRejectionKind::RetainedInjected),
        (
            1u64,
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::DoubleFree),
        ),
        (
            2u64,
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::OutOfRange),
        ),
        (3u64, frame::FrameRejectionKind::NotDetached),
        (4u64, frame::FrameRejectionKind::Duplicate),
    ];
    let mut table_batch = frame::RejectedTableBatch::new();
    for (offset, kind) in table_entries {
        if !table_batch.push(
            frame::PhysAddr(table_base.saturating_add(offset.saturating_mul(PAGE))),
            kind,
        ) {
            fail(460);
        }
    }
    let tables_before = table_retire::quarantined_tables();
    let table_ids_before = table_retire::rejected_table_identities();
    let overflow_before = table_retire::overflow_records();
    table_retire::quarantine_rejected_tables(table_batch);
    if table_retire::quarantined_tables().saturating_sub(tables_before) != 1
        || table_retire::rejected_table_identities().saturating_sub(table_ids_before) != 5
        || table_retire::overflow_records() == overflow_before
    {
        fail(461);
    }
    for (offset, kind) in table_entries {
        if table_retire::rejected_table_disposition(PhysAddr(
            table_base.saturating_add(offset.saturating_mul(PAGE)),
        )) != Some(kind)
        {
            fail(462);
        }
    }

    let frame_base = 0x0000_0000_4000_0000u64;
    let frame_entries = [
        (0u64, frame::FrameRejectionKind::TableOwned),
        (1u64, frame::FrameRejectionKind::Duplicate),
        (
            2u64,
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::OutOfRange),
        ),
        (3u64, frame::FrameRejectionKind::RetainedInjected),
    ];
    let mut frame_batch = frame::RejectedFrameBatch::new();
    for (offset, kind) in frame_entries {
        if !frame_batch.push(
            frame::PhysAddr(frame_base.saturating_add(offset.saturating_mul(PAGE))),
            kind,
        ) {
            fail(463);
        }
    }
    let frames_before = table_retire::quarantined_frames();
    let frame_ids_before = table_retire::rejected_frame_identities();
    let overflow_before = table_retire::overflow_records();
    table_retire::quarantine_rejected_frames(frame_batch);
    if table_retire::quarantined_frames().saturating_sub(frames_before) != 1
        || table_retire::rejected_frame_identities().saturating_sub(frame_ids_before) != 4
        || table_retire::overflow_records() == overflow_before
    {
        fail(464);
    }
    for (offset, kind) in frame_entries {
        if table_retire::rejected_frame_disposition(PhysAddr(
            frame_base.saturating_add(offset.saturating_mul(PAGE)),
        )) != Some(kind)
        {
            fail(465);
        }
    }
    kprintln!("km01: overflow-rejection-identities ok tables=5 frames=4");
}

fn preinstall_user_leaf(
    space: &mut UserAddressSpace,
    address: u64,
    physical: frame::PhysAddr,
    step: u32,
) -> frame::PhysAddr {
    let Some(virt) = VirtAddr::new(address) else {
        fail(step);
    };
    {
        let mut mapper = match space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(step),
        };
        if mapper
            .map(
                virt,
                PhysAddr(physical.0),
                PageFlags::user_rw(),
                PageSize::Size4K,
            )
            .is_err()
        {
            fail(step);
        }
    }
    let path = table_path(space.root(), address);
    let Some(leaf) = path.last() else {
        fail(step.saturating_add(1));
    };
    frame::PhysAddr(leaf.0)
}

fn test_prot_none_rollback_ownership() {
    // A) The first and only leaf publication is already supervisor-only. The object mapping keeps
    // its backing alive after the last external handle closes, and explicit revocation removes the
    // leaf without disturbing a foreign sibling.
    let target = match process::new_empty_process() {
        Ok(process) => process,
        Err(_) => fail(600),
    };
    let sparse = filled_sparse_object(1, 601);
    let pre = alloc_frame();
    let object_frame = match sparse.frame_at(0) {
        Some(physical) => physical,
        None => fail(602),
    };
    let free_before;
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(609);
        };
        preinstall_user_leaf(space, USER_BASE + PAGE, pre, 610);
        free_before = frame::stats().free_bytes;
        let result = space.map_memobj(USER_BASE, PAGE, 0, 0, 0, sparse.clone(), true, None);
        if result.is_err() || space.object_at(USER_BASE).is_none() {
            fail(603);
        }
        let Some((physical, flags)) = translate_user_space_flags(space, USER_BASE) else {
            fail(644);
        };
        if physical.0 != object_frame || flags.is_user() || !flags.is_present() {
            fail(646);
        }
        if translate_user_space(space, USER_BASE + PAGE).map(|p| p.0) != Some(pre.0) {
            fail(647);
        }
    }
    let weak = MemShared::downgrade(&sparse);
    drop(sparse);
    if frame::stats().free_bytes != free_before {
        fail(615);
    }
    process::register_pid(&target);
    let Some(object) = weak.upgrade() else {
        process::unregister_pid(target.id);
        fail(616);
    };
    if uspace::revoke_backing_pages(&object, 0) != Ok(()) || object.frame_at(0).is_some() {
        process::unregister_pid(target.id);
        fail(617);
    }
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            process::unregister_pid(target.id);
            fail(618);
        };
        if translate_user_space(space, USER_BASE).is_some()
            || translate_user_space(space, USER_BASE + PAGE).map(|p| p.0) != Some(pre.0)
        {
            process::unregister_pid(target.id);
            fail(619);
        }
    }
    process::unregister_pid(target.id);
    drop(object);
    drop(target);
    if frame::free_frame(pre).is_err() {
        fail(620);
    }

    // B) A later installation conflict rolls back an earlier directly published PROT_NONE leaf.
    // No VMA or object mapping may survive, and closing the last handle releases both frames.
    let mut space = user_space();
    let sparse = filled_sparse_object(2, 621);
    let pre = alloc_frame();
    preinstall_user_leaf(&mut space, USER_BASE + PAGE, pre, 622);
    let free_before = frame::stats().free_bytes;
    let result = space.map_memobj(USER_BASE, 2 * PAGE, 0, 0, 0, sparse.clone(), true, None);
    if result != Err(Errno::EEXIST)
        || translate_user_space(&mut space, USER_BASE).is_some()
        || translate_user_space(&mut space, USER_BASE + PAGE).map(|p| p.0) != Some(pre.0)
        || space.vmas().find(USER_BASE).is_some()
        || space.object_at(USER_BASE).is_some()
    {
        fail(623);
    }
    drop(sparse);
    if frame::stats().free_bytes != free_before.saturating_add(2 * PAGE) {
        fail(624);
    }
    drop(space);
    if frame::free_frame(pre).is_err() {
        fail(625);
    }
    kprintln!("km01: prot-none-rollback-ownership ok");
}

fn test_quarantined_slot_reuse() {
    check_quarantined_slot(0);
    check_quarantined_slot(64);
    kprintln!("km01: quarantined-slot-reuse ok");
}

fn check_quarantined_slot(prior: u64) {
    let rw = (prot::READ | prot::WRITE) as u8;
    let mut space = user_space();
    let pre = alloc_frame();
    let slot = USER_BASE.saturating_add(prior.saturating_mul(PAGE));
    let conflict = slot.saturating_add(PAGE);
    let Some(page1_virt) = VirtAddr::new(conflict) else {
        fail(621);
    };
    {
        let mut mapper = match space.mapper() {
            Ok(mapper) => mapper,
            Err(_) => fail(621),
        };
        if mapper
            .map(
                page1_virt,
                PhysAddr(pre.0),
                PageFlags::user_rw(),
                PageSize::Size4K,
            )
            .is_err()
        {
            fail(621);
        }
    }
    let root = space.root().0;
    let path = table_path(PhysAddr(root), conflict);
    let Some(leaf) = path.last() else {
        fail(622);
    };
    let free_before = frame::stats().free_bytes;
    let quarantined_before = table_retire::quarantined_frames();
    // Each earlier installation reads and writes the same leaf table.
    let occurrence = prior.saturating_mul(2).saturating_add(5);
    paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), occurrence);
    let len = prior.saturating_add(2).saturating_mul(PAGE);
    let result = space.map_anonymous(USER_BASE, len, rw);
    paging::test_disarm_table_read_failure();
    if result != Err(Errno::EIO) {
        fail(623);
    }
    let Some(page0) = translate_user_space(&mut space, slot) else {
        fail(624);
    };
    if page0.0 == pre.0
        || translate_user_space(&mut space, conflict).map(|p| p.0) != Some(pre.0)
        || space.vmas().find(conflict).is_some()
        || frame::stats().free_bytes != free_before.saturating_sub(PAGE)
        || table_retire::quarantined_frames() != quarantined_before.saturating_add(1)
        || table_retire::rejected_frame_disposition(PhysAddr(page0.0))
            != Some(frame::FrameRejectionKind::Retained)
    {
        fail(625);
    }
    // The unresolved slot must not accept a new reservation, and teardown must neither reclaim
    // its retained frame nor disturb the pre-existing leaf.
    if space.map_anonymous(slot, PAGE, 0).is_ok()
        || translate_user_space(&mut space, slot).map(|p| p.0) != Some(page0.0)
    {
        fail(626);
    }
    let table_frames = table_path(PhysAddr(root), USER_BASE);
    let free_before_drop = frame::stats().free_bytes;
    drop(space);
    if frame::stats().free_bytes
        != free_before_drop
            .saturating_add(((table_frames.len() as u64).saturating_add(1)).saturating_mul(PAGE))
        || frame::free_frame(pre).is_err()
    {
        fail(627);
    }
}

fn test_initfs_failed_batch_ownership() {
    check_initfs_failed_batch(0);
    check_initfs_failed_batch(64);
    kprintln!("km01: initfs-rollback-ownership ok");
}

fn check_initfs_failed_batch(prior: u64) {
    let read = prot::READ as u8;
    let mut space = user_space();
    let pre = alloc_frame();
    let slot = USER_BASE.saturating_add(prior.saturating_mul(PAGE));
    let conflict = slot.saturating_add(PAGE);
    preinstall_user_leaf(&mut space, conflict, pre, 650);
    let root = space.root().0;
    let path = table_path(PhysAddr(root), conflict);
    let Some(leaf) = path.last() else {
        fail(651);
    };
    let len = prior.saturating_add(2).saturating_mul(PAGE);
    if initfs::verified_len().is_none_or(|image_len| image_len < len) {
        fail(652);
    }
    // The failed batch installs `slot`, conflicts at `conflict`, then loses its rollback clear.
    let occurrence = prior.saturating_mul(2).saturating_add(5);
    paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), occurrence);
    let result = space.map_initfs(USER_BASE, len, 0, read, read);
    paging::test_disarm_table_read_failure();
    if result != Err(Errno::EIO) {
        fail(653);
    }
    let Some((installed, _)) = translate_user_space_flags(&mut space, slot) else {
        fail(654);
    };
    // SAFETY: paging published the copied BootInfo before initfs initialisation and it is
    // immutable afterwards; this selftest runs after that publication.
    let expected = unsafe { (*paging::boot_info_ptr()).initfs.base }
        .saturating_add(prior.saturating_mul(PAGE));
    if installed.0 != expected
        || translate_user_space(&mut space, conflict).map(|physical| physical.0) != Some(pre.0)
    {
        fail(655);
    }
    let Some(vma) = space.vmas().find(slot) else {
        fail(656);
    };
    if vma.start() != USER_BASE
        || vma.len() != prior.saturating_add(1).saturating_mul(PAGE)
        || vma.prot() != read
        || vma.max_prot() != read
        || vma.backing() != (Backing::Initfs { offset: 0 })
        || space.vmas().find(conflict).is_some()
    {
        fail(657);
    }
    // The unresolved initfs leaf must remain behind its original VMA, not become a new
    // reservation; the foreign sibling must remain outside that retained range.
    if space.map_anonymous(slot, PAGE, 0).is_ok()
        || translate_user_space(&mut space, slot).map(|physical| physical.0) != Some(expected)
        || space.vmas().find(slot).map(|vma| vma.backing()) != Some(Backing::Initfs { offset: 0 })
        || space.vmas().find(conflict).is_some()
    {
        fail(658);
    }
    drop(space);
    if frame::free_frame(pre).is_err() {
        fail(659);
    }
}

fn test_rollback_ownership_foreign() {
    let rw = (prot::READ | prot::WRITE) as u8;

    // Object-backed: a surviving foreign mapping must retain its object/grant/client metadata.
    // Shrink must see the live mapping even though the failed syscall never registered an alias.
    let target = match process::new_empty_process() {
        Ok(process) => process,
        Err(_) => fail(500),
    };
    let sparse = filled_sparse_object(2, 501);
    let pre = alloc_frame();
    let object_frame = match sparse.frame_at(0) {
        Some(physical) => physical,
        None => fail(505),
    };
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            fail(506);
        };
        let leaf = preinstall_user_leaf(space, USER_BASE + PAGE, pre, 507);
        let objects_before = space.test_side_table_lengths().0;
        let free_before = frame::stats().free_bytes;
        paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), 4);
        let result = space.map_memobj(USER_BASE, 2 * PAGE, 0, rw, rw, sparse.clone(), true, None);
        paging::test_disarm_table_read_failure();
        if result != Err(Errno::EIO)
            || space.test_side_table_lengths().0 != objects_before.saturating_add(1)
            || space.object_at(USER_BASE).is_none()
            || frame::stats().free_bytes != free_before
        {
            fail(508);
        }
        if translate_user_space(space, USER_BASE).map(|physical| physical.0) != Some(object_frame)
            || translate_user_space(space, USER_BASE + PAGE).map(|physical| physical.0)
                != Some(pre.0)
        {
            fail(509);
        }
    }
    process::register_pid(&target);
    if uspace::revoke_backing_pages(&sparse, 0) != Ok(()) {
        process::unregister_pid(target.id);
        fail(510);
    }
    {
        let mut guard = target.address_space.lock();
        let Some(space) = guard.as_mut() else {
            process::unregister_pid(target.id);
            fail(511);
        };
        if translate_user_space(space, USER_BASE).is_some() || sparse.frame_at(0).is_some() {
            process::unregister_pid(target.id);
            fail(512);
        }
    }
    process::unregister_pid(target.id);
    drop(target);
    if frame::free_frame(pre).is_err() {
        fail(513);
    }
    drop(sparse);
    kprintln!("km01: object-rollback-ownership ok");

    // DMA-backed: the retained DmaMapping owns the buffer Arc after the caller drops the last
    // handle, and later destruction does not classify its surviving leaf as private anonymous.
    let mut space = user_space();
    let pre = alloc_frame();
    let leaf = preinstall_user_leaf(&mut space, USER_BASE + PAGE, pre, 520);
    let Some(buffer) = crate::driver::DmaBuffer::test_alloc(2) else {
        fail(521);
    };
    let dma_before = space.test_side_table_lengths().3;
    let free_before = frame::stats().free_bytes;
    paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), 4);
    let result = space.map_dma(USER_BASE, 2 * PAGE, 0, true, false, buffer.clone());
    paging::test_disarm_table_read_failure();
    if result != Err(Errno::EIO)
        || space.test_side_table_lengths().3 != dma_before.saturating_add(1)
        || frame::stats().free_bytes != free_before
    {
        fail(522);
    }
    if translate_user_space(&mut space, USER_BASE).map(|physical| physical.0) != buffer.frame_at(0)
        || translate_user_space(&mut space, USER_BASE + PAGE).map(|physical| physical.0)
            != Some(pre.0)
    {
        fail(523);
    }
    drop(buffer);
    if frame::stats().free_bytes != free_before {
        fail(524);
    }
    drop(space);
    if frame::free_frame(pre).is_err() {
        fail(525);
    }
    kprintln!("km01: dma-rollback-ownership ok");

    // MMIO: retained device metadata keeps the hardware frame out of the private anonymous free
    // path on subsequent destruction.
    let mut space = user_space();
    let device = alloc_frame();
    let pre = alloc_frame();
    let leaf = preinstall_user_leaf(&mut space, USER_BASE + PAGE, pre, 530);
    let mmio_before = space.test_side_table_lengths().2;
    paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), 4);
    let result = space.map_mmio(USER_BASE, 2 * PAGE, device.0, true);
    paging::test_disarm_table_read_failure();
    if result != Err(Errno::EIO)
        || space.test_side_table_lengths().2 != mmio_before.saturating_add(1)
    {
        fail(531);
    }
    if translate_user_space(&mut space, USER_BASE).map(|physical| physical.0) != Some(device.0)
        || translate_user_space(&mut space, USER_BASE + PAGE).map(|physical| physical.0)
            != Some(pre.0)
    {
        fail(532);
    }
    drop(space);
    if frame::free_frame(device).is_err() {
        fail(533);
    }
    if frame::free_frame(pre).is_err() {
        fail(534);
    }
    kprintln!("km01: mmio-rollback-ownership ok");
}

fn translate_kernel(address: u64) -> Option<PhysAddr> {
    let virt = VirtAddr::new(address)?;
    paging::with_kernel_mapper(|mapper| mapper.translate(virt).map(|(physical, _, _)| physical))
        .ok()
        .flatten()
}

fn test_heap_rollback_ownership() {
    // Adjacent to the top of the unused tail of the heap layout, outside the heap growth limit.
    let base = 0xFFFF_DFFF_FFE0_0000u64;
    let pre = alloc_frame();
    let Some(pre_virt) = VirtAddr::new(base + PAGE) else {
        fail(540);
    };
    match paging::with_kernel_mapper(|mapper| {
        mapper.map(
            pre_virt,
            PhysAddr(pre.0),
            PageFlags::kernel_rw(),
            PageSize::Size4K,
        )
    }) {
        Ok(Ok(())) => {}
        _ => fail(541),
    }
    let Some(root) = paging::kernel_root() else {
        fail(542);
    };
    let path = table_path(root, base + PAGE);
    let Some(leaf) = path.last() else {
        fail(543);
    };
    let free_before = frame::stats().free_bytes;
    let quarantined_before = table_retire::quarantined_frames();
    paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), 5);
    let result = paging::test_heap_map_at(base, 2 * PAGE);
    paging::test_disarm_table_read_failure();
    if result != Err(MapError::RollbackIncomplete) {
        fail(544);
    }
    let Some(page0) = translate_kernel(base) else {
        fail(545);
    };
    if page0.0 == pre.0
        || translate_kernel(base + PAGE).map(|physical| physical.0) != Some(pre.0)
        || frame::stats().free_bytes != free_before.saturating_sub(PAGE)
        || table_retire::quarantined_frames() != quarantined_before.saturating_add(1)
        || table_retire::rejected_frame_disposition(PhysAddr(page0.0))
            != Some(frame::FrameRejectionKind::Retained)
    {
        fail(546);
    }
    // Remove the pre-existing leaf and release its caller-owned frame; the quarantined kernel
    // leaf remains mapped under its durable frame owner.
    match paging::with_kernel_mapper(|mapper| {
        mapper.unmap(VirtAddr::new(base + PAGE).ok_or(MapError::NotCanonical)?)
    }) {
        Ok(Ok(_)) => {}
        _ => fail(547),
    }
    if frame::free_frame(pre).is_err() {
        fail(548);
    }
    kprintln!("km01: heap-rollback-reconcile ok");
}

fn test_heap_growth_rejection_free() {
    let base = 0xFFFF_DFFF_FFC0_0000u64;
    let pre = alloc_frame();
    let Some(pre_virt) = VirtAddr::new(base + PAGE) else {
        fail(630);
    };
    match paging::with_kernel_mapper(|mapper| {
        mapper.map(
            pre_virt,
            PhysAddr(pre.0),
            PageFlags::kernel_rw(),
            PageSize::Size4K,
        )
    }) {
        Ok(Ok(())) => {}
        _ => fail(630),
    }
    let Some(root) = paging::kernel_root() else {
        fail(631);
    };
    let path = table_path(root, base + PAGE);
    let Some(leaf) = path.last() else {
        fail(632);
    };
    let free_before = frame::stats().free_bytes;
    let quarantined_before = table_retire::quarantined_frames();
    paging::test_arm_table_read_failure_at(PhysAddr(leaf.0), 5);
    heap::test_arm_no_spare_allocation();
    let result = heap::test_with_growth_lock(|| paging::test_heap_map_at(base, 2 * PAGE));
    let alloc_attempts = heap::test_disarm_no_spare_allocation();
    paging::test_disarm_table_read_failure();
    if result != Err(MapError::RollbackIncomplete) {
        fail(633);
    }
    if alloc_attempts != 0 {
        fail(634);
    }
    let Some(page0) = translate_kernel(base) else {
        fail(635);
    };
    if page0.0 == pre.0
        || translate_kernel(base + PAGE).map(|physical| physical.0) != Some(pre.0)
        || frame::stats().free_bytes != free_before.saturating_sub(PAGE)
        || table_retire::quarantined_frames() != quarantined_before.saturating_add(1)
        || table_retire::rejected_frame_disposition(PhysAddr(page0.0))
            != Some(frame::FrameRejectionKind::Retained)
    {
        fail(636);
    }
    // Nested table construction rejection under the same growth lock and exhausted fallbacks must
    // also complete through allocation-free terminal containment with exact disposition.
    let Some((table, _token)) = frame::alloc_zeroed_table_frame() else {
        fail(637);
    };
    let table_ids_before = table_retire::rejected_table_identities();
    let tables_before = table_retire::quarantined_tables();
    let terminal_before = table_retire::terminal_rejection_batches();
    heap::test_arm_no_spare_allocation();
    let quarantined = heap::test_with_growth_lock(|| {
        table_retire::quarantine_failed_unlinked(
            PhysAddr(table.0),
            frame::FreeError::FaultInjection,
        )
    });
    let attempts = heap::test_disarm_no_spare_allocation();
    if !quarantined
        || attempts != 0
        || table_retire::rejected_table_identities() != table_ids_before.saturating_add(1)
        || table_retire::quarantined_tables() != tables_before.saturating_add(1)
        || table_retire::terminal_rejection_batches() != terminal_before.saturating_add(1)
        || table_retire::rejected_table_disposition(PhysAddr(table.0))
            != Some(frame::FrameRejectionKind::RetainedInjected)
    {
        fail(638);
    }
    match paging::with_kernel_mapper(|mapper| mapper.unmap(pre_virt)) {
        Ok(Ok(_)) => {}
        _ => fail(639),
    }
    if frame::free_frame(pre).is_err() {
        fail(640);
    }
    kprintln!("km01: heap-growth-rejection-free ok allocs=0");
}

fn test_rejection_fallback_exhaustion() {
    let table_fill_base = 0x0000_0000_6000_0000u64;
    let table_cross_base = 0x0000_0000_6100_0000u64;
    let table_full_base = 0x0000_0000_6200_0000u64;
    let mut fill = 0u64;
    loop {
        let used = table_retire::rejection_fallback_used(true);
        if used >= table_retire::REJECTION_FALLBACK_SLOTS.saturating_sub(1) {
            break;
        }
        let mut batch = frame::RejectedTableBatch::new();
        if !batch.push(
            frame::PhysAddr(table_fill_base.saturating_add(fill.saturating_mul(PAGE))),
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::OutOfRange),
        ) {
            fail(550);
        }
        table_retire::quarantine_rejected_tables(batch);
        fill = fill.saturating_add(1);
        if fill > table_retire::REJECTION_FALLBACK_SLOTS as u64 {
            fail(551);
        }
    }
    let table_cross = [
        (
            table_cross_base,
            frame::FrameRejectionKind::RetainedInjected,
        ),
        (
            table_cross_base.saturating_add(PAGE),
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::DoubleFree),
        ),
    ];
    let mut cross_batch = frame::RejectedTableBatch::new();
    for (physical, kind) in table_cross {
        if !cross_batch.push(frame::PhysAddr(physical), kind) {
            fail(552);
        }
    }
    let tables_before = table_retire::quarantined_tables();
    let table_ids_before = table_retire::rejected_table_identities();
    table_retire::quarantine_rejected_tables(cross_batch);
    if table_retire::rejection_fallback_used(true) != table_retire::REJECTION_FALLBACK_SLOTS
        || table_retire::quarantined_tables() != tables_before.saturating_add(1)
        || table_retire::rejected_table_identities() != table_ids_before.saturating_add(2)
    {
        fail(553);
    }
    for (physical, kind) in table_cross {
        if table_retire::rejected_table_disposition(PhysAddr(physical)) != Some(kind) {
            fail(554);
        }
    }
    let table_full = [
        (table_full_base, frame::FrameRejectionKind::RetainedInjected),
        (
            table_full_base.saturating_add(PAGE),
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::OutOfRange),
        ),
        (
            table_full_base.saturating_add(2 * PAGE),
            frame::FrameRejectionKind::NotDetached,
        ),
        (
            table_full_base.saturating_add(3 * PAGE),
            frame::FrameRejectionKind::Duplicate,
        ),
    ];
    let mut full_batch = frame::RejectedTableBatch::new();
    for (physical, kind) in table_full {
        if !full_batch.push(frame::PhysAddr(physical), kind) {
            fail(555);
        }
    }
    let tables_before = table_retire::quarantined_tables();
    let table_ids_before = table_retire::rejected_table_identities();
    table_retire::quarantine_rejected_tables(full_batch);
    if table_retire::quarantined_tables() != tables_before.saturating_add(1)
        || table_retire::rejected_table_identities() != table_ids_before.saturating_add(4)
    {
        fail(556);
    }
    for (physical, kind) in table_full {
        if table_retire::rejected_table_disposition(PhysAddr(physical)) != Some(kind) {
            fail(557);
        }
    }
    // Allocation failure after a fully exhausted fallback must move the complete unrecorded
    // batch into terminal containment with every identity/reason still queryable.
    let table_terminal_base = 0x0000_0000_6300_0000u64;
    let table_terminal = [
        (
            table_terminal_base,
            frame::FrameRejectionKind::RetainedInjected,
        ),
        (
            table_terminal_base.saturating_add(PAGE),
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::OutOfRange),
        ),
    ];
    let mut terminal_batch = frame::RejectedTableBatch::new();
    for (physical, kind) in table_terminal {
        if !terminal_batch.push(frame::PhysAddr(physical), kind) {
            fail(558);
        }
    }
    let terminal_before = table_retire::terminal_rejection_batches();
    let tables_before = table_retire::quarantined_tables();
    let table_ids_before = table_retire::rejected_table_identities();
    table_retire::test_arm_rejection_overflow_allocation_failure();
    table_retire::quarantine_rejected_tables(terminal_batch);
    table_retire::test_disarm_rejection_overflow_allocation_failure();
    if table_retire::terminal_rejection_batches() != terminal_before.saturating_add(1)
        || table_retire::quarantined_tables() != tables_before.saturating_add(1)
        || table_retire::rejected_table_identities() != table_ids_before.saturating_add(2)
    {
        fail(559);
    }
    for (physical, kind) in table_terminal {
        if table_retire::rejected_table_disposition(PhysAddr(physical)) != Some(kind) {
            fail(560);
        }
    }
    // Heap-backed overflow remains usable after one terminal batch.
    let table_after_terminal = 0x0000_0000_6400_0000u64;
    let mut after_batch = frame::RejectedTableBatch::new();
    if !after_batch.push(
        frame::PhysAddr(table_after_terminal),
        frame::FrameRejectionKind::Retained,
    ) {
        fail(561);
    }
    let table_ids_before = table_retire::rejected_table_identities();
    table_retire::quarantine_rejected_tables(after_batch);
    if table_retire::rejected_table_identities() != table_ids_before.saturating_add(1)
        || table_retire::rejected_table_disposition(PhysAddr(table_after_terminal))
            != Some(frame::FrameRejectionKind::Retained)
    {
        fail(562);
    }

    let frame_fill_base = 0x0000_0000_7000_0000u64;
    let frame_cross_base = 0x0000_0000_7100_0000u64;
    let frame_full_base = 0x0000_0000_7200_0000u64;
    let mut fill = 0u64;
    loop {
        let used = table_retire::rejection_fallback_used(false);
        if used >= table_retire::REJECTION_FALLBACK_SLOTS.saturating_sub(1) {
            break;
        }
        let mut batch = frame::RejectedFrameBatch::new();
        if !batch.push(
            frame::PhysAddr(frame_fill_base.saturating_add(fill.saturating_mul(PAGE))),
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::OutOfRange),
        ) {
            fail(560);
        }
        table_retire::quarantine_rejected_frames(batch);
        fill = fill.saturating_add(1);
        if fill > table_retire::REJECTION_FALLBACK_SLOTS as u64 {
            fail(561);
        }
    }
    let frame_cross = [
        (
            frame_cross_base,
            frame::FrameRejectionKind::RetainedInjected,
        ),
        (
            frame_cross_base.saturating_add(PAGE),
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::DoubleFree),
        ),
    ];
    let mut cross_batch = frame::RejectedFrameBatch::new();
    for (physical, kind) in frame_cross {
        if !cross_batch.push(frame::PhysAddr(physical), kind) {
            fail(562);
        }
    }
    let frames_before = table_retire::quarantined_frames();
    let frame_ids_before = table_retire::rejected_frame_identities();
    table_retire::quarantine_rejected_frames(cross_batch);
    if table_retire::rejection_fallback_used(false) != table_retire::REJECTION_FALLBACK_SLOTS
        || table_retire::quarantined_frames() != frames_before.saturating_add(1)
        || table_retire::rejected_frame_identities() != frame_ids_before.saturating_add(2)
    {
        fail(563);
    }
    for (physical, kind) in frame_cross {
        if table_retire::rejected_frame_disposition(PhysAddr(physical)) != Some(kind) {
            fail(564);
        }
    }
    let frame_full = [
        (frame_full_base, frame::FrameRejectionKind::TableOwned),
        (
            frame_full_base.saturating_add(PAGE),
            frame::FrameRejectionKind::Duplicate,
        ),
        (
            frame_full_base.saturating_add(2 * PAGE),
            frame::FrameRejectionKind::NotAllocated(frame::FreeError::OutOfRange),
        ),
        (
            frame_full_base.saturating_add(3 * PAGE),
            frame::FrameRejectionKind::Retained,
        ),
    ];
    let mut full_batch = frame::RejectedFrameBatch::new();
    for (physical, kind) in frame_full {
        if !full_batch.push(frame::PhysAddr(physical), kind) {
            fail(565);
        }
    }
    let frames_before = table_retire::quarantined_frames();
    let frame_ids_before = table_retire::rejected_frame_identities();
    table_retire::quarantine_rejected_frames(full_batch);
    if table_retire::quarantined_frames() != frames_before.saturating_add(1)
        || table_retire::rejected_frame_identities() != frame_ids_before.saturating_add(4)
    {
        fail(566);
    }
    for (physical, kind) in frame_full {
        if table_retire::rejected_frame_disposition(PhysAddr(physical)) != Some(kind) {
            fail(567);
        }
    }
    test_heap_growth_rejection_free();
    let frame_terminal_base = 0x0000_0000_7300_0000u64;
    let frame_terminal = [
        (frame_terminal_base, frame::FrameRejectionKind::Retained),
        (
            frame_terminal_base.saturating_add(PAGE),
            frame::FrameRejectionKind::TableOwned,
        ),
    ];
    let mut terminal_batch = frame::RejectedFrameBatch::new();
    for (physical, kind) in frame_terminal {
        if !terminal_batch.push(frame::PhysAddr(physical), kind) {
            fail(568);
        }
    }
    let terminal_before = table_retire::terminal_rejection_batches();
    let frames_before = table_retire::quarantined_frames();
    let frame_ids_before = table_retire::rejected_frame_identities();
    table_retire::test_arm_rejection_overflow_allocation_failure();
    table_retire::quarantine_rejected_frames(terminal_batch);
    table_retire::test_disarm_rejection_overflow_allocation_failure();
    if table_retire::terminal_rejection_batches() != terminal_before.saturating_add(1)
        || table_retire::quarantined_frames() != frames_before.saturating_add(1)
        || table_retire::rejected_frame_identities() != frame_ids_before.saturating_add(2)
    {
        fail(569);
    }
    for (physical, kind) in frame_terminal {
        if table_retire::rejected_frame_disposition(PhysAddr(physical)) != Some(kind) {
            fail(570);
        }
    }
    kprintln!("km01: rejection-fallback-exhausted ok tables=9 frames=9");
}

fn test_retirement_event_ordering() {
    if smp::online_cpus() < 2 {
        fail(660);
    }
    let rw = (prot::READ | prot::WRITE) as u8;
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err() {
        fail(661);
    }
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let table_frames = table_path(PhysAddr(root), USER_BASE);
    if table_frames.len() != 3 {
        fail(662);
    }
    let target = start_root_target(root, incarnation);
    frame::arm_retirement_trace();
    let deferred = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(663),
    };
    arm_delayed_completion();
    let completed = deferred.finish();
    clear_completion_injection();
    if !completed {
        fail(664);
    }

    // Force the next allocation to reuse one exact released table identity. This avoids relying
    // on aggregate free-byte changes or on the allocator's unrelated allocation order.
    let Some(subject) = table_frames.first().copied() else {
        fail(662);
    };
    let frame_number = subject.0 / PAGE;
    // The release may be cached on a CPU. Drain through the existing policy control so the
    // exact-frame contiguous probe observes the released identity rather than a cache miss.
    frame::set_percpu_enabled(false);
    let reused = frame::alloc_contiguous_range(1, 1, frame_number, frame_number.saturating_add(1));
    frame::set_percpu_enabled(true);
    if reused.map(|physical| physical.0) != Some(subject.0) {
        kprintln!(
            "km01: reuse subject={:#x} reused={:?} table={} free={} quarantined={}",
            subject.0,
            reused,
            frame::is_table_frame(frame::PhysAddr(subject.0)),
            frame::stats().free_bytes,
            table_retire::quarantined_tables()
        );
        fail(665);
    }
    let mut events = Vec::new();
    let lost = frame::take_retirement_events(&mut events);
    let operation = events
        .iter()
        .find(|event| {
            event.kind == frame::RetirementEventKind::AllocatorRelease && event.frame == subject.0
        })
        .map(|event| event.operation)
        .unwrap_or(0);
    if operation == 0 {
        fail(666);
    }
    if let Err(error) = frame::validate_retirement_operation(&events, operation, subject.0) {
        kprintln!("km01: event-order error={error} operation={operation}");
        fail(667);
    }
    if lost != 0 {
        fail(668);
    }
    if frame::free_frame(reused.unwrap_or(frame::PhysAddr(subject.0))).is_err() {
        fail(669);
    }
    stop_root_target(root, &target);
    drop(space);
    kprintln!("km01: retirement-event-order ok");
}

fn test_acknowledgement_recording_race() {
    if smp::online_cpus() < 2 {
        fail(680);
    }
    let rw = (prot::READ | prot::WRITE) as u8;
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err() {
        fail(681);
    }
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let table_frames = table_path(PhysAddr(root), USER_BASE);
    if table_frames.len() != 3 {
        fail(682);
    }
    let target = start_root_target(root, incarnation);
    frame::arm_retirement_trace();
    let deferred = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(683),
    };
    frame::test_arm_ack_signal_pause(1);
    let completed = deferred.finish();
    wait_until(684, frame::test_ack_signal_pause_reached);

    // The shooter has returned from finish() while the target is paused immediately after its
    // first completion store. Force exact-frame reuse and drain before allowing the target handler
    // to return, so a late handler record cannot hide completion that outran its evidence.
    let Some(subject) = table_frames.first().copied() else {
        frame::test_resume_ack_signal();
        fail(682);
    };
    let frame_number = subject.0 / PAGE;
    frame::set_percpu_enabled(false);
    let reused = frame::alloc_contiguous_range(1, 1, frame_number, frame_number.saturating_add(1));
    frame::set_percpu_enabled(true);
    let mut events = Vec::new();
    let lost = frame::take_retirement_events(&mut events);
    let operation = events
        .iter()
        .find(|event| {
            event.kind == frame::RetirementEventKind::AllocatorRelease && event.frame == subject.0
        })
        .map(|event| event.operation)
        .unwrap_or(0);
    let validation = frame::validate_retirement_operation(&events, operation, subject.0);
    frame::test_resume_ack_signal();

    if !completed {
        fail(685);
    }
    if reused.map(|physical| physical.0) != Some(subject.0) {
        fail(686);
    }
    if operation == 0 {
        fail(687);
    }
    if let Err(error) = validation {
        kprintln!("km01: ack-recording-race error={error} operation={operation}");
        fail(688);
    }
    if lost != 0 {
        fail(689);
    }
    if frame::free_frame(reused.unwrap_or(frame::PhysAddr(subject.0))).is_err() {
        fail(690);
    }
    stop_root_target(root, &target);
    drop(space);
    kprintln!("km01: acknowledgement-recording-race ok");
}

#[cfg(target_arch = "x86_64")]
fn test_pending_delivery_publication_order() {
    use crate::sched::smp::shootdown;
    if smp::online_cpus() < 2 {
        fail(700);
    }
    shootdown::test_reset_publication_pause();
    shootdown::test_reset_nested_delivery();
    let rw = (prot::READ | prot::WRITE) as u8;
    let second = USER_BASE.saturating_add(PageSize::Size2M.bytes());
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err()
        || space.map_anonymous(second, PAGE, rw).is_err()
    {
        fail(701);
    }
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let first_tables = table_path(PhysAddr(root), USER_BASE);
    let second_tables = table_path(PhysAddr(root), second);
    if first_tables.len() != 3 || second_tables.len() != 3 {
        fail(702);
    }
    let target = start_root_target(root, incarnation);
    frame::arm_retirement_trace();

    // Request A completes through the NMI while the target keeps IF clear, leaving A's fixed IPI
    // pending. Request B pauses inside `publish_pending` immediately after PENDING changes. The
    // corrected order has already recorded B's snapshot; moving that record after this boundary
    // recreates the rejected ordering and makes A's fixed IPI invalidate before the snapshot.
    let deferred_a = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(703),
    };
    if !deferred_a.finish() {
        fail(704);
    }
    let flushes_after_a = shootdown::flush_count(1);
    let deferred_b = match space.unmap(second, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(705),
    };
    shootdown::test_arm_publication_pause(1);
    let completed = deferred_b.finish();
    let observed = shootdown::test_publication_delivery_observed();
    let flushes_after_b = shootdown::flush_count(1);

    let Some(subject) = second_tables.first().copied() else {
        fail(702);
    };
    let frame_number = subject.0 / PAGE;
    frame::set_percpu_enabled(false);
    let reused = frame::alloc_contiguous_range(1, 1, frame_number, frame_number.saturating_add(1));
    frame::set_percpu_enabled(true);
    let mut events = Vec::new();
    let lost = frame::take_retirement_events(&mut events);
    let operation = events
        .iter()
        .find(|event| {
            event.kind == frame::RetirementEventKind::AllocatorRelease && event.frame == subject.0
        })
        .map(|event| event.operation)
        .unwrap_or(0);
    let validation = frame::validate_retirement_operation(&events, operation, subject.0);
    shootdown::test_disarm_publication_pause();

    if !completed {
        fail(706);
    }
    if !observed {
        fail(707);
    }
    if flushes_after_b != flushes_after_a.saturating_add(1) {
        kprintln!(
            "km01: pending-delivery flushes before={} after={}",
            flushes_after_a,
            flushes_after_b
        );
        fail(708);
    }
    if reused.map(|physical| physical.0) != Some(subject.0) {
        fail(709);
    }
    if operation == 0 {
        fail(710);
    }
    if let Err(error) = validation {
        kprintln!("km01: pending-delivery error={error} operation={operation}");
        fail(711);
    }
    if lost != 0 {
        fail(712);
    }
    if frame::free_frame(reused.unwrap_or(frame::PhysAddr(subject.0))).is_err() {
        fail(713);
    }
    stop_root_target(root, &target);
    drop(space);
    shootdown::test_reset_publication_pause();
    kprintln!("km01: pending-delivery-publication-order ok");
}

#[cfg(target_arch = "x86_64")]
fn test_nested_fixed_nmi_invalidations() {
    use crate::sched::smp::shootdown;
    if smp::online_cpus() < 2 {
        fail(720);
    }
    shootdown::test_reset_nested_delivery();
    shootdown::test_reset_publication_pause();
    let rw = (prot::READ | prot::WRITE) as u8;
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err() {
        fail(721);
    }
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let table_frames = table_path(PhysAddr(root), USER_BASE);
    if table_frames.len() != 3 {
        fail(722);
    }
    let target = start_root_target(root, incarnation);
    frame::arm_retirement_trace();
    let deferred = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(723),
    };

    // The fixed handler pauses after recording its invalidation. The normal fallback timer then
    // sends an NMI, which records the same matching flush before the outer handler can store LAST.
    let flushes_before = shootdown::flush_count(1);
    shootdown::test_arm_nested_delivery(1);
    let completed = deferred.finish();
    wait_until(725, shootdown::test_nested_delivery_observed);
    let observed = shootdown::test_nested_delivery_observed();
    let flushes_after = shootdown::flush_count(1);

    let Some(subject) = table_frames.first().copied() else {
        fail(722);
    };
    let frame_number = subject.0 / PAGE;
    frame::set_percpu_enabled(false);
    let reused = frame::alloc_contiguous_range(1, 1, frame_number, frame_number.saturating_add(1));
    frame::set_percpu_enabled(true);
    let mut events = Vec::new();
    let lost = frame::take_retirement_events(&mut events);
    let operation = events
        .iter()
        .find(|event| {
            event.kind == frame::RetirementEventKind::AllocatorRelease && event.frame == subject.0
        })
        .map(|event| event.operation)
        .unwrap_or(0);
    let request = events
        .iter()
        .find(|event| {
            event.operation == operation
                && event.kind == frame::RetirementEventKind::TargetSnapshot
                && event.target == 1
        })
        .map(|event| event.detail)
        .unwrap_or(0);
    let invalidations = events
        .iter()
        .filter(|event| {
            event.operation == operation
                && event.kind == frame::RetirementEventKind::Invalidation
                && event.target == 1
                && event.detail == request
        })
        .count();
    let validation = frame::validate_retirement_operation(&events, operation, subject.0);
    shootdown::test_disarm_nested_delivery();

    if !completed {
        fail(724);
    }
    if !observed {
        fail(725);
    }
    if flushes_after != flushes_before.saturating_add(2) {
        kprintln!(
            "km01: nested-delivery flushes before={} after={}",
            flushes_before,
            flushes_after
        );
        fail(726);
    }
    if reused.map(|physical| physical.0) != Some(subject.0) {
        fail(727);
    }
    if operation == 0 {
        fail(728);
    }
    if request == 0 {
        fail(729);
    }
    if invalidations != 2 {
        kprintln!("km01: nested-delivery invalidations={invalidations}");
        fail(730);
    }
    if let Err(error) = validation {
        kprintln!("km01: nested-delivery error={error} operation={operation}");
        fail(731);
    }
    if lost != 0 {
        fail(732);
    }
    if frame::free_frame(reused.unwrap_or(frame::PhysAddr(subject.0))).is_err() {
        fail(733);
    }
    stop_root_target(root, &target);
    drop(space);
    shootdown::test_reset_nested_delivery();
    kprintln!("km01: nested-fixed-nmi-invalidations ok");
}

#[cfg(target_arch = "x86_64")]
fn test_cross_request_delivery_attribution() {
    use crate::sched::smp::shootdown;
    if smp::online_cpus() < 2 {
        fail(740);
    }
    shootdown::test_reset_cross_request_delivery();
    shootdown::test_reset_nested_delivery();
    shootdown::test_reset_publication_pause();
    let rw = (prot::READ | prot::WRITE) as u8;
    let second = USER_BASE.saturating_add(PageSize::Size1G.bytes().saturating_mul(512));
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err()
        || space.map_anonymous(second, PAGE, rw).is_err()
    {
        fail(741);
    }
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let first_tables = table_path(PhysAddr(root), USER_BASE);
    let second_tables = table_path(PhysAddr(root), second);
    if first_tables.len() != 3
        || second_tables.len() != 3
        || first_tables
            .iter()
            .any(|frame| second_tables.contains(frame))
    {
        fail(742);
    }
    let target = start_root_target(root, incarnation);
    frame::arm_retirement_trace();

    // A's outer fixed handler pauses before mailbox capture. A's fallback NMI completes the
    // request, allowing B to replace the mailbox and publish while that outer handler is suspended.
    let deferred_a = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(743),
    };
    shootdown::test_arm_cross_request_delivery(1);
    let completed_a = deferred_a.finish();
    if !completed_a {
        fail(744);
    }
    let deferred_b = match space.unmap(second, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(745),
    };
    // B's publication releases the outer handler. B's own delivery is gated until that handler
    // exits, so any stale record is ordered before B's valid response.
    let completed_b = deferred_b.finish();
    if !completed_b {
        fail(746);
    }
    wait_until(747, shootdown::test_cross_request_delivery_observed);
    let observed = shootdown::test_cross_request_delivery_observed();

    let Some(first_subject) = first_tables.first().copied() else {
        fail(742);
    };
    let Some(second_subject) = second_tables.first().copied() else {
        fail(742);
    };
    frame::set_percpu_enabled(false);
    let first_number = first_subject.0 / PAGE;
    let reused_a =
        frame::alloc_contiguous_range(1, 1, first_number, first_number.saturating_add(1));
    let second_number = second_subject.0 / PAGE;
    let reused_b =
        frame::alloc_contiguous_range(1, 1, second_number, second_number.saturating_add(1));
    frame::set_percpu_enabled(true);

    let mut events = Vec::new();
    let lost = frame::take_retirement_events(&mut events);
    let operation_a = events
        .iter()
        .find(|event| {
            event.kind == frame::RetirementEventKind::AllocatorRelease
                && event.frame == first_subject.0
        })
        .map(|event| event.operation)
        .unwrap_or(0);
    let operation_b = events
        .iter()
        .find(|event| {
            event.kind == frame::RetirementEventKind::AllocatorRelease
                && event.frame == second_subject.0
        })
        .map(|event| event.operation)
        .unwrap_or(0);
    let sequence_a = events
        .iter()
        .find(|event| {
            event.operation == operation_a
                && event.kind == frame::RetirementEventKind::TargetSnapshot
                && event.target == 1
        })
        .map(|event| event.detail)
        .unwrap_or(0);
    let sequence_b = events
        .iter()
        .find(|event| {
            event.operation == operation_b
                && event.kind == frame::RetirementEventKind::TargetSnapshot
                && event.target == 1
        })
        .map(|event| event.detail)
        .unwrap_or(0);
    let validation_a = frame::validate_retirement_operation(&events, operation_a, first_subject.0);
    let validation_b = frame::validate_retirement_operation(&events, operation_b, second_subject.0);
    let cross_attribution = events.iter().any(|event| {
        event.operation == operation_b
            && event.kind == frame::RetirementEventKind::Invalidation
            && event.detail == sequence_a
    });
    shootdown::test_disarm_cross_request_delivery();

    if !observed {
        fail(747);
    }
    if reused_a.map(|physical| physical.0) != Some(first_subject.0) {
        fail(748);
    }
    if reused_b.map(|physical| physical.0) != Some(second_subject.0) {
        fail(749);
    }
    if operation_a == 0 {
        fail(750);
    }
    if operation_b == 0 {
        fail(751);
    }
    if sequence_a == 0 {
        fail(752);
    }
    if sequence_b == 0 {
        fail(753);
    }
    if sequence_a == sequence_b {
        fail(754);
    }
    if let Err(error) = validation_a {
        kprintln!("km01: cross-request A error={error} operation={operation_a}");
        fail(755);
    }
    if let Err(error) = validation_b {
        kprintln!("km01: cross-request B error={error} operation={operation_b}");
        fail(756);
    }
    if cross_attribution {
        kprintln!("km01: cross-request attribution operation={operation_b} sequence={sequence_a}");
        fail(757);
    }
    if lost != 0 {
        fail(758);
    }
    if frame::free_frame(reused_a.unwrap_or(frame::PhysAddr(first_subject.0))).is_err() {
        fail(759);
    }
    if frame::free_frame(reused_b.unwrap_or(frame::PhysAddr(second_subject.0))).is_err() {
        fail(760);
    }
    stop_root_target(root, &target);
    drop(space);
    shootdown::test_reset_cross_request_delivery();
    kprintln!("km01: cross-request-delivery-attribution ok");
}

fn test_release_before_ack_negative_control() {
    if smp::online_cpus() < 2 {
        fail(670);
    }
    let rw = (prot::READ | prot::WRITE) as u8;
    let mut space = user_space();
    if space.map_anonymous(USER_BASE, PAGE, rw).is_err() {
        fail(671);
    }
    let root = space.root().0;
    let incarnation = space.root_incarnation();
    let table_frames = table_path(PhysAddr(root), USER_BASE);
    if table_frames.len() != 3 {
        fail(672);
    }
    let target = start_root_target(root, incarnation);
    frame::arm_retirement_trace();
    let deferred = match space.unmap(USER_BASE, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(673),
    };
    table_retire::test_arm_release_before_ack();
    arm_delayed_completion();
    let completed = deferred.finish();
    clear_completion_injection();
    table_retire::test_disarm_release_before_ack();
    if completed {
        fail(674);
    }
    let mut events = Vec::new();
    let lost = frame::take_retirement_events(&mut events);
    let Some(subject) = table_frames.first().copied() else {
        fail(672);
    };
    let operation = events
        .iter()
        .find(|event| {
            event.kind == frame::RetirementEventKind::AllocatorRelease && event.frame == subject.0
        })
        .map(|event| event.operation)
        .unwrap_or(0);
    if operation == 0 {
        fail(675);
    }
    match frame::validate_retirement_operation(&events, operation, subject.0) {
        Err("release before acknowledgement") => {}
        Ok(()) => fail(676),
        Err(error) => {
            kprintln!("km01: negative-control unexpected error={error}");
            fail(677);
        }
    }
    if lost != 0 {
        fail(678);
    }
    stop_root_target(root, &target);
    drop(space);
    kprintln!("km01: release-before-ack-negative-control ok");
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

    // A destroyed root that is still published on an application processor must retain its
    // mapped data, backing object, pins and whole table tree. The remote CPU continuously
    // validates both mappings through destruction and after the failed destruction attempt.
    let active_va = USER_BASE.saturating_add(PageSize::Size2M.bytes().saturating_mul(2));
    let backing_va = USER_BASE.saturating_add(PageSize::Size2M.bytes().saturating_mul(3));
    let active_word = 0x1357_9BDFu32;
    let backing_word = 0x2468_ACE0u32;
    if space.map_anonymous(active_va, PAGE, rw).is_err()
        || space
            .write_user(active_va, &active_word.to_le_bytes())
            .is_err()
    {
        fail(201);
    }
    let backing = match MemObject::new(1) {
        Ok(object) => object,
        Err(_) => fail(202),
    };
    let Some(backing_physical) = backing.frame_at(0) else {
        fail(203);
    };
    if space
        .map_memobj(backing_va, PAGE, 0, rw, rw, backing.clone(), true, None)
        .is_err()
        || space
            .write_user(backing_va, &backing_word.to_le_bytes())
            .is_err()
    {
        fail(204);
    }
    let weak_backing = MemShared::downgrade(&backing);
    drop(backing);
    let table_frames = table_path(PhysAddr(root), active_va);
    if table_frames.len() != 3 {
        fail(205);
    }
    TARGET_ACCESS_VA_A.store(active_va, Ordering::Release);
    TARGET_ACCESS_VALUE_A.store(active_word, Ordering::Release);
    TARGET_ACCESS_VA_B.store(backing_va, Ordering::Release);
    TARGET_ACCESS_VALUE_B.store(backing_word, Ordering::Release);
    TARGET_ACCESS_FAILED.store(false, Ordering::Release);
    TARGET_PHASE1_ACK.store(false, Ordering::Release);
    TARGET_PHASE2_ACK.store(false, Ordering::Release);
    TARGET_READER_READY.store(false, Ordering::Release);
    TARGET_ACCESS_PHASE.store(TARGET_PHASE_IDLE, Ordering::Release);
    TARGET_ACTIVE_ARM.store(true, Ordering::Release);
    wait_until(206, || TARGET_READER_READY.load(Ordering::Acquire));
    let target_cpu = TARGET_CPU.load(Ordering::Acquire);
    let roots_before = uspace::quarantined_roots();
    let tables_before = uspace::quarantined_tables();
    let spaces_before = uspace::quarantined_spaces();
    let free_before_drop = frame::stats().free_bytes;
    // Hold destruction in the production post-publication departure wait. CPU 1 observes the
    // retirement marker, performs a fresh acknowledged pair of reads, then releases the gate.
    ROOT_LIFECYCLE.begin_handoff(target_cpu, root, incarnation);
    TARGET_ACCESS_PHASE.store(TARGET_PHASE_RETIRE, Ordering::Release);
    drop(space);
    if !TARGET_PHASE1_ACK.load(Ordering::Acquire) {
        fail(207);
    }
    // Require a distinct fresh pair after drop has returned; the retirement-phase pair cannot
    // satisfy this phase because the phase is only published here.
    TARGET_ACCESS_PHASE.store(TARGET_PHASE_POST_DROP, Ordering::Release);
    wait_until(208, || TARGET_PHASE2_ACK.load(Ordering::Acquire));
    let root_delta = uspace::quarantined_roots().saturating_sub(roots_before);
    let table_delta = uspace::quarantined_tables().saturating_sub(tables_before);
    let space_delta = uspace::quarantined_spaces().saturating_sub(spaces_before);
    if root_delta != 1 || table_delta < 4 || space_delta != 1 {
        fail(210);
    }
    if frame::stats().free_bytes != free_before_drop {
        fail(211);
    }
    let backing_survived = weak_backing.upgrade().is_some_and(|object| {
        object.frame_at(0) == Some(backing_physical) && object.has_borrowed_mapping()
    });
    if !backing_survived
        || !ROOT_LIFECYCLE.is_retiring(incarnation)
        || !ROOT_LIFECYCLE.validate_binding(root, incarnation)
        || ROOT_LIFECYCLE.validate_active_binding(root, incarnation)
    {
        fail(212);
    }
    if !frame::is_table_frame(frame::PhysAddr(root))
        || table_frames
            .iter()
            .any(|table| !frame::is_table_frame(frame::PhysAddr(table.0)))
    {
        fail(213);
    }
    // Disarm only after the post-drop acknowledgement, then join the reader before inspecting
    // its sticky failure flag and reporting success.
    stop_root_target(root, &target);
    TARGET_ACTIVE_ARM.store(false, Ordering::Release);
    TARGET_ACCESS_PHASE.store(TARGET_PHASE_IDLE, Ordering::Release);
    let retire_ack = TARGET_PHASE1_ACK.load(Ordering::Acquire);
    let post_ack = TARGET_PHASE2_ACK.load(Ordering::Acquire);
    let reader_failed = TARGET_ACCESS_FAILED.load(Ordering::Acquire);
    let backing_retained = weak_backing
        .upgrade()
        .is_some_and(|object| object.frame_at(0) == Some(backing_physical));
    if reader_failed
        || !retire_ack
        || !post_ack
        || uspace::retry_quarantined_destruction(incarnation)
        || !backing_retained
        || !ROOT_LIFECYCLE.is_retiring(incarnation)
        || ROOT_LIFECYCLE.validate_active_binding(root, incarnation)
        || !frame::is_table_frame(frame::PhysAddr(root))
    {
        fail(214);
    }
    kprintln!(
        "km01: root-quarantine ok roots={} tables={}",
        root_delta,
        table_delta
    );
    kprintln!(
        "km01: active-root-retention ok spaces={} retire_ack=1 post_ack=1",
        space_delta
    );
    drop(target);
}

fn monitor() {
    test_single_without_pruning();
    test_pruning_and_completion_gate();
    test_range_and_partial_failure();
    test_mapping_replacement();
    test_capacity_and_conservation();
    test_exception_ownership();
    test_review_exception_paths();
    test_prot_none_rollback_ownership();
    test_quarantined_slot_reuse();
    test_initfs_failed_batch_ownership();
    test_rollback_ownership_foreign();
    test_heap_rollback_ownership();
    test_remote_completion();
    test_retirement_event_ordering();
    test_acknowledgement_recording_race();
    #[cfg(target_arch = "x86_64")]
    {
        test_pending_delivery_publication_order();
        test_nested_fixed_nmi_invalidations();
        test_cross_request_delivery_attribution();
    }
    test_partial_root_quarantine_freeslot();
    test_refused_root_teardown();
    test_release_rejection_batch_quarantine();
    test_address_space_quarantine_capacity();
    test_rejection_overflow_identities();
    test_rejection_fallback_exhaustion();
    test_release_rejection_batch_overflow();
    test_partial_root_quarantine_overflow();
    test_owner_rejects_foreign_address_space();
    test_failed_owner_cannot_seal();
    test_abandoned_pending_quarantine();
    test_confirmed_drop_quarantine();
    test_capture_partial_removal_quarantines();
    test_allocator_boundary();
    test_rejected_release_quarantine();
    test_concurrent_release_race();
    test_release_before_ack_negative_control();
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
