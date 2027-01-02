// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Page-table retirement ownership and allocation-independent failure quarantine.
//!
//! A page-table frame has explicit ownership phases:
//!
//! 1. **Attached** — linked from a live root and owned by the address space.
//! 2. **Detaching** — bound before pruning to the mapper root, retained root-incarnation lease and
//!    declared range in [`RemovalOwner`]; the mapper rejects foreign roots, out-of-range or
//!    post-seal removals and records actual removed coverage.
//! 3. **Pending retirement** — [`PendingTableRetirement`] owns the sealed collection and its
//!    lease. Completion drives the architectural shootdown itself; no caller-supplied receipt or
//!    Boolean can authorize release. A matching failure moves into [`QuarantinedTables`].
//! 4. **Completion-confirmed** — [`ConfirmedTables`] is produced only after the operation's own
//!    successful completion. It either consumes the frames for validated allocator release or,
//!    if dropped, quarantines and accounts them automatically.
//!
//! Whole-root destruction runs as one exclusive retirement operation holding the
//! [`Retirement`] token returned by `begin_retirement` through switch departure, inactivity,
//! A03 architectural retirement and the private tree walk. Its detach loop owns every frame it
//! removed; no arbitrary slice can be passed to its release path.
//!
//! Failure is fail-stop: failed, abandoned and partially completed operations move their owned
//! tables into a fixed-size static quarantine ledger. The ledger stores already-owned vectors by
//! move, so recording a failure never allocates. If the fixed record table is exhausted, the
//! owned record is deliberately leaked (never freed), the frame ownership remains allocated in
//! the frame layer, and monotonic overflow counters record the event. No failed record is
//! discarded and no quarantined frame can re-enter the allocator.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use raven_kmem::Shared as Arc;
use raven_rmm::{DetachedTables, Encoding, PageList, PhysAddr};

use crate::kprintln;
use crate::memory::aspace::{RootTeardown, SealedRemoval};
use crate::memory::frame;
use crate::memory::paging;
use crate::memory::root_lifecycle::{ROOT_LIFECYCLE, Retirement, RootIncarnation, RootLease};
use crate::memory::uspace::ObjectMapping;
use crate::process::handle::MemObject;

/// Fixed quarantine record slots. No heap allocation is needed to record a failure.
pub(crate) const QUARANTINE_RECORD_SLOTS: usize = 48;
/// Fixed quarantined-root slots for failed address-space destruction.
pub(crate) const QUARANTINE_ROOT_SLOTS: usize = 16;
/// Fixed records for refused root teardowns; no tree memory is touched to record these.
pub(crate) const QUARANTINE_REFUSED_SLOTS: usize = 16;
/// Durable fallback entries for rejected identities when the main record table is full.
pub(crate) const REJECTION_FALLBACK_SLOTS: usize = 512;

#[derive(Clone, Copy)]
struct FallbackRejection {
    frame: PhysAddr,
    kind: frame::FrameRejectionKind,
    used: bool,
}

impl FallbackRejection {
    const fn new() -> Self {
        Self {
            frame: PhysAddr(0),
            kind: frame::FrameRejectionKind::NotDetached,
            used: false,
        }
    }
}

struct RejectionFallback {
    tables: [FallbackRejection; REJECTION_FALLBACK_SLOTS],
    frames: [FallbackRejection; REJECTION_FALLBACK_SLOTS],
}

impl RejectionFallback {
    const fn new() -> Self {
        Self {
            tables: [const { FallbackRejection::new() }; REJECTION_FALLBACK_SLOTS],
            frames: [const { FallbackRejection::new() }; REJECTION_FALLBACK_SLOTS],
        }
    }
}

static REJECTION_FALLBACK: spin::Mutex<RejectionFallback> =
    spin::Mutex::new(RejectionFallback::new());

/// Heap-backed durable overflow node for rejection batches beyond the fixed fallback.
///
/// Nodes are allocated and populated outside all spin locks, then linked under the overflow lock
/// without allocating. They live for the lifetime of the boot so every identity/reason remains
/// queryable; this is the durable tier beyond the fixed 512-slot allocation-free fallback.
struct OverflowRejectionNode {
    entries: Vec<FallbackRejection>,
    next: usize,
}

struct RejectionOverflow {
    tables: usize,
    frames: usize,
}

impl RejectionOverflow {
    const fn new() -> Self {
        Self {
            tables: 0,
            frames: 0,
        }
    }
}

static REJECTION_OVERFLOW: spin::Mutex<RejectionOverflow> =
    spin::Mutex::new(RejectionOverflow::new());

/// Allocation-free terminal storage for rejection batches when neither the fixed prefix nor a
/// durable overflow allocation can be used (for example while the heap growth lock is held).
///
/// Capacity covers one bounded maximal heap mapping transaction plus nested table rejections.
/// Exhausting the terminal arrays halts fail-stop with the caller's record still live so no
/// identity or disposition can be discarded.
const TERMINAL_TABLE_SLOTS: usize = 128;
const TERMINAL_FRAME_SLOTS: usize = 1024;

struct TerminalRejections {
    tables: [FallbackRejection; TERMINAL_TABLE_SLOTS],
    table_len: usize,
    frames: [FallbackRejection; TERMINAL_FRAME_SLOTS],
    frame_len: usize,
}

impl TerminalRejections {
    const fn new() -> Self {
        Self {
            tables: [const { FallbackRejection::new() }; TERMINAL_TABLE_SLOTS],
            table_len: 0,
            frames: [const { FallbackRejection::new() }; TERMINAL_FRAME_SLOTS],
            frame_len: 0,
        }
    }
}

static TERMINAL_REJECTIONS: spin::Mutex<TerminalRejections> =
    spin::Mutex::new(TerminalRejections::new());
static TEST_FAIL_REJECTION_OVERFLOW: AtomicBool = AtomicBool::new(false);

const REJECTION_SCOPE_CPUS: usize = crate::sched::smp::MAX_CPUS;
static ALLOCATION_FREE_REJECTION_SCOPE: [AtomicU32; REJECTION_SCOPE_CPUS] =
    [const { AtomicU32::new(0) }; REJECTION_SCOPE_CPUS];

fn rejection_scope_cpu() -> usize {
    crate::sched::smp::percpu::this_cpu().min(REJECTION_SCOPE_CPUS.saturating_sub(1))
}

/// Scope guard for rejection recording during heap mapping/growth, where consulting the global
/// allocator could recursively acquire GROW_LOCK.
pub(crate) struct RejectionAllocationFreeGuard {
    cpu: usize,
}

impl Drop for RejectionAllocationFreeGuard {
    fn drop(&mut self) {
        if let Some(slot) = ALLOCATION_FREE_REJECTION_SCOPE.get(self.cpu) {
            let _ = slot.fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                Some(value.saturating_sub(1))
            });
        }
    }
}

pub(crate) fn allocation_free_rejections() -> RejectionAllocationFreeGuard {
    let cpu = rejection_scope_cpu();
    if let Some(slot) = ALLOCATION_FREE_REJECTION_SCOPE.get(cpu) {
        let _ = slot.fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            Some(value.saturating_add(1))
        });
    }
    RejectionAllocationFreeGuard { cpu }
}

fn rejection_allocation_free() -> bool {
    ALLOCATION_FREE_REJECTION_SCOPE
        .get(rejection_scope_cpu())
        .is_some_and(|slot| slot.load(Ordering::Acquire) != 0)
}

/// One failed unmap or capture retirement retained for the lifetime of the boot.
struct QuarantineRecord {
    frames: Option<Vec<u64>>,
    capture_frames: PageList,
    mappings: Option<Vec<ObjectMapping>>,
    tables: DetachedTables,
    detached_tables: Option<Vec<PhysAddr>>,
    rejected_tables: frame::RejectedTableBatch,
    rejected_frames: frame::RejectedFrameBatch,
}

impl QuarantineRecord {
    const fn new() -> Self {
        Self {
            frames: None,
            capture_frames: PageList::new(),
            mappings: None,
            tables: DetachedTables::empty(),
            detached_tables: None,
            rejected_tables: frame::RejectedTableBatch::new(),
            rejected_frames: frame::RejectedFrameBatch::new(),
        }
    }

    fn is_free(&self) -> bool {
        self.frames.is_none()
            && self.capture_frames.is_empty()
            && self.mappings.is_none()
            && self.tables.is_empty()
            && self.detached_tables.is_none()
            && self.rejected_tables.is_empty()
            && self.rejected_frames.is_empty()
    }
}

/// A root whose tree could not be proven quiescent when the address space was destroyed.
struct RootRecord {
    root: PhysAddr,
    tables: u64,
    complete: bool,
}

impl RootRecord {
    const fn new() -> Self {
        Self {
            root: PhysAddr(0),
            tables: 0,
            complete: false,
        }
    }

    fn is_free(&self) -> bool {
        self.root.0 == 0 && self.tables == 0
    }
}

/// One root teardown refused before any ownership or memory traversal was established.
#[derive(Clone, Copy)]
struct RefusedRootRecord {
    #[allow(dead_code)] // retained forensic record; no memory is dereferenced for it
    root: u64,
    #[allow(dead_code)]
    incarnation: u64,
    used: bool,
}

impl RefusedRootRecord {
    const fn new() -> Self {
        Self {
            root: 0,
            incarnation: 0,
            used: false,
        }
    }
}

struct Ledger {
    records: [QuarantineRecord; QUARANTINE_RECORD_SLOTS],
    roots: [RootRecord; QUARANTINE_ROOT_SLOTS],
    refused: [RefusedRootRecord; QUARANTINE_REFUSED_SLOTS],
}

impl Ledger {
    const fn new() -> Self {
        Self {
            records: [const { QuarantineRecord::new() }; QUARANTINE_RECORD_SLOTS],
            roots: [const { RootRecord::new() }; QUARANTINE_ROOT_SLOTS],
            refused: [RefusedRootRecord::new(); QUARANTINE_REFUSED_SLOTS],
        }
    }
}

static LEDGER: spin::Mutex<Ledger> = spin::Mutex::new(Ledger::new());

static QUARANTINED_FRAMES: AtomicU64 = AtomicU64::new(0);
static QUARANTINED_TABLES: AtomicU64 = AtomicU64::new(0);
static QUARANTINED_RANGES: AtomicU64 = AtomicU64::new(0);
static QUARANTINED_ROOTS: AtomicU64 = AtomicU64::new(0);
static REJECTED_TABLE_IDENTITIES: AtomicU64 = AtomicU64::new(0);
static REJECTED_FRAME_IDENTITIES: AtomicU64 = AtomicU64::new(0);
static REJECTION_FALLBACK_OVERFLOW: AtomicU64 = AtomicU64::new(0);
static REJECTION_TERMINAL_BATCHES: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_RECORDS: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_FRAMES: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_TABLES: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_ROOTS: AtomicU64 = AtomicU64::new(0);
static NEXT_RETIREMENT_OPERATION: AtomicU64 = AtomicU64::new(0);
static ABANDONED_TABLE_RETIREMENTS: AtomicU64 = AtomicU64::new(0);
static REFUSED_ROOT_TEARDOWNS: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_REFUSED_ROOTS: AtomicU64 = AtomicU64::new(0);
static INCOMPLETE_ROOT_COUNTS: AtomicU64 = AtomicU64::new(0);
/// Selftest-only deterministic failure after N detached frames in a whole-root walk.
static TEST_PARTIAL_DETACH_FAIL_AFTER: AtomicU64 = AtomicU64::new(u64::MAX);
/// One-shot negative control: release confirmed tables before the architectural acknowledgement.
static TEST_RELEASE_BEFORE_ACK: AtomicBool = AtomicBool::new(false);

pub(crate) fn test_arm_release_before_ack() {
    TEST_RELEASE_BEFORE_ACK.store(true, Ordering::Release);
}

pub(crate) fn test_disarm_release_before_ack() {
    TEST_RELEASE_BEFORE_ACK.store(false, Ordering::Release);
}

pub(crate) fn test_arm_partial_detach_failure(detached_frames: u64) {
    TEST_PARTIAL_DETACH_FAIL_AFTER.store(detached_frames, Ordering::Release);
}

pub(crate) fn test_disarm_partial_detach_failure() {
    TEST_PARTIAL_DETACH_FAIL_AFTER.store(u64::MAX, Ordering::Release);
}

fn test_partial_detach_failure(detached: usize) -> bool {
    let limit = TEST_PARTIAL_DETACH_FAIL_AFTER.load(Ordering::Acquire);
    if limit == u64::MAX || (detached as u64) < limit {
        return false;
    }
    let _ = TEST_PARTIAL_DETACH_FAIL_AFTER.compare_exchange(
        limit,
        u64::MAX,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    true
}

/// Allocate a non-wrapping removal operation identifier; `None` fails closed on exhaustion.
pub(crate) fn next_retirement_operation() -> Option<u64> {
    let mut current = NEXT_RETIREMENT_OPERATION.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(1)?;
        match NEXT_RETIREMENT_OPERATION.compare_exchange_weak(
            current,
            next,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(next),
            Err(observed) => current = observed,
        }
    }
}

/// Number of table retirement guards dropped without an explicit disposition.
pub fn abandoned_table_retirements() -> u64 {
    ABANDONED_TABLE_RETIREMENTS.load(Ordering::Acquire)
}

/// Data frames retained because a revocation was unconfirmed.
pub fn quarantined_frames() -> u64 {
    QUARANTINED_FRAMES.load(Ordering::Acquire)
}

/// Page-table frames retained because completion was unconfirmed or the root was not quiescent.
pub fn quarantined_tables() -> u64 {
    QUARANTINED_TABLES.load(Ordering::Acquire)
}

/// Unmaps/captures that ended in quarantine.
pub fn quarantined_ranges() -> u64 {
    QUARANTINED_RANGES.load(Ordering::Acquire)
}

/// Address-space roots whose trees were retained because no quiescence proof was available.
pub fn quarantined_roots() -> u64 {
    QUARANTINED_ROOTS.load(Ordering::Acquire)
}

/// Number of quarantined root records whose tree count was incomplete.
pub(crate) fn incomplete_root_counts() -> u64 {
    INCOMPLETE_ROOT_COUNTS.load(Ordering::Acquire)
}

/// Completeness recorded for a quarantined root identity, when stored in a root slot.
pub(crate) fn quarantined_root_complete(root: PhysAddr) -> Option<bool> {
    let ledger = LEDGER.lock();
    ledger
        .roots
        .iter()
        .find(|record| record.root == root)
        .map(|record| record.complete)
}

/// Exact table-rejection identities recorded with per-frame dispositions.
pub(crate) fn rejected_table_identities() -> u64 {
    REJECTED_TABLE_IDENTITIES.load(Ordering::Acquire)
}

/// Exact ordinary-frame rejection identities recorded with per-frame dispositions.
pub(crate) fn rejected_frame_identities() -> u64 {
    REJECTED_FRAME_IDENTITIES.load(Ordering::Acquire)
}

/// Fixed fallback slots currently occupied for a rejection class (test diagnostic).
pub(crate) fn rejection_fallback_used(table: bool) -> usize {
    let fallback = REJECTION_FALLBACK.lock();
    let entries = if table {
        &fallback.tables
    } else {
        &fallback.frames
    };
    entries.iter().filter(|entry| entry.used).count()
}

/// True when the ledger retains the exact table frame identity in any quarantine record.
pub(crate) fn quarantined_table_contains(frame: PhysAddr) -> bool {
    let ledger = LEDGER.lock();
    let retained = ledger.records.iter().any(|record| {
        record.tables.contains_frame(frame)
            || record
                .detached_tables
                .as_ref()
                .is_some_and(|frames| frames.contains(&frame))
            || record
                .rejected_tables
                .as_slice()
                .iter()
                .any(|candidate| candidate.0 == frame.0)
    }) || ledger.roots.iter().any(|root| root.root == frame);
    if retained {
        return true;
    }
    drop(ledger);
    rejected_table_disposition(frame).is_some()
}

fn retain_rejection_fallback(
    entries: &mut [FallbackRejection],
    frame: PhysAddr,
    kind: frame::FrameRejectionKind,
) -> bool {
    let Some(slot) = entries.iter_mut().find(|slot| !slot.used) else {
        return false;
    };
    *slot = FallbackRejection {
        frame,
        kind,
        used: true,
    };
    true
}

fn store_fixed_tables(batch: &frame::RejectedTableBatch) -> usize {
    let len = batch.len();
    let mut stored = 0usize;
    let mut fallback = REJECTION_FALLBACK.lock();
    for index in 0..len {
        let Some(frame) = batch.as_slice().get(index) else {
            break;
        };
        let Some(kind) = batch.kind(index) else {
            break;
        };
        if !retain_rejection_fallback(&mut fallback.tables, PhysAddr(frame.0), kind) {
            break;
        }
        stored = stored.saturating_add(1);
    }
    stored
}

fn store_fixed_frames(batch: &frame::RejectedFrameBatch) -> usize {
    let len = batch.len();
    let mut stored = 0usize;
    let mut fallback = REJECTION_FALLBACK.lock();
    for index in 0..len {
        let Some(frame) = batch.as_slice().get(index) else {
            break;
        };
        let Some(kind) = batch.kind(index) else {
            break;
        };
        if !retain_rejection_fallback(&mut fallback.frames, PhysAddr(frame.0), kind) {
            break;
        }
        stored = stored.saturating_add(1);
    }
    stored
}

fn push_rejection_overflow(table: bool, entries: Vec<FallbackRejection>) -> Result<(), ()> {
    if entries.is_empty() {
        return Ok(());
    }
    if TEST_FAIL_REJECTION_OVERFLOW.swap(false, Ordering::AcqRel) {
        return Err(());
    }
    let entry_count = u64::try_from(entries.len()).unwrap_or(u64::MAX);
    let mut storage = Vec::new();
    storage.try_reserve_exact(1).map_err(|_| ())?;
    storage.push(OverflowRejectionNode { entries, next: 0 });
    let node = storage.as_mut_ptr() as usize;
    core::mem::forget(storage);
    let mut overflow = REJECTION_OVERFLOW.lock();
    let head = if table {
        overflow.tables
    } else {
        overflow.frames
    };
    // SAFETY: `node` points to the forgotten single-element Vec allocation and remains live for
    // the rest of the boot. Only this locked publication writes its `next` field before linking;
    // query paths only read published nodes.
    unsafe {
        (*(node as *mut OverflowRejectionNode)).next = head;
    }
    if table {
        overflow.tables = node;
    } else {
        overflow.frames = node;
    }
    drop(overflow);
    let previous = REJECTION_FALLBACK_OVERFLOW.fetch_add(entry_count, Ordering::AcqRel);
    if previous == 0 {
        kprintln!(
            "km01: rejection fallback full; retaining {entry_count} identities in durable overflow"
        );
    }
    Ok(())
}

fn overflow_table_entries(
    batch: &frame::RejectedTableBatch,
    start: usize,
) -> Result<Vec<FallbackRejection>, ()> {
    let len = batch.len().saturating_sub(start);
    let mut entries = Vec::new();
    entries.try_reserve_exact(len).map_err(|_| ())?;
    for index in start..batch.len() {
        let Some(frame) = batch.as_slice().get(index) else {
            return Err(());
        };
        let Some(kind) = batch.kind(index) else {
            return Err(());
        };
        entries.push(FallbackRejection {
            frame: PhysAddr(frame.0),
            kind,
            used: true,
        });
    }
    Ok(entries)
}

fn overflow_frame_entries(
    batch: &frame::RejectedFrameBatch,
    start: usize,
) -> Result<Vec<FallbackRejection>, ()> {
    let len = batch.len().saturating_sub(start);
    let mut entries = Vec::new();
    entries.try_reserve_exact(len).map_err(|_| ())?;
    for index in start..batch.len() {
        let Some(frame) = batch.as_slice().get(index) else {
            return Err(());
        };
        let Some(kind) = batch.kind(index) else {
            return Err(());
        };
        entries.push(FallbackRejection {
            frame: PhysAddr(frame.0),
            kind,
            used: true,
        });
    }
    Ok(entries)
}

fn terminal_store_tables(batch: &frame::RejectedTableBatch, start: usize) {
    let count = batch.len().saturating_sub(start);
    if count == 0 {
        return;
    }
    let mut terminal = TERMINAL_REJECTIONS.lock();
    if terminal.table_len.saturating_add(count) > TERMINAL_TABLE_SLOTS {
        drop(terminal);
        // No storage remains for the complete unrecorded batch. Fail-stop with the caller's
        // owned record still live so neither ownership nor identity can be discarded.
        crate::arch::halt();
    }
    let mut stored = 0usize;
    for index in start..batch.len() {
        let (Some(frame), Some(kind)) = (batch.as_slice().get(index), batch.kind(index)) else {
            continue;
        };
        let index = terminal.table_len;
        let Some(slot) = terminal.tables.get_mut(index) else {
            drop(terminal);
            crate::arch::halt();
        };
        *slot = FallbackRejection {
            frame: PhysAddr(frame.0),
            kind,
            used: true,
        };
        terminal.table_len = terminal.table_len.saturating_add(1);
        stored = stored.saturating_add(1);
    }
    drop(terminal);
    if stored != count {
        crate::arch::halt();
    }
    REJECTION_FALLBACK_OVERFLOW.fetch_add(count as u64, Ordering::AcqRel);
    REJECTION_TERMINAL_BATCHES.fetch_add(1, Ordering::AcqRel);
    kprintln!(
        "km01: rejection overflow allocation unavailable; terminal containment identities={count}"
    );
}

fn terminal_store_frames(batch: &frame::RejectedFrameBatch, start: usize) {
    let count = batch.len().saturating_sub(start);
    if count == 0 {
        return;
    }
    let mut terminal = TERMINAL_REJECTIONS.lock();
    if terminal.frame_len.saturating_add(count) > TERMINAL_FRAME_SLOTS {
        drop(terminal);
        crate::arch::halt();
    }
    let mut stored = 0usize;
    for index in start..batch.len() {
        let (Some(frame), Some(kind)) = (batch.as_slice().get(index), batch.kind(index)) else {
            continue;
        };
        let index = terminal.frame_len;
        let Some(slot) = terminal.frames.get_mut(index) else {
            drop(terminal);
            crate::arch::halt();
        };
        *slot = FallbackRejection {
            frame: PhysAddr(frame.0),
            kind,
            used: true,
        };
        terminal.frame_len = terminal.frame_len.saturating_add(1);
        stored = stored.saturating_add(1);
    }
    drop(terminal);
    if stored != count {
        crate::arch::halt();
    }
    REJECTION_FALLBACK_OVERFLOW.fetch_add(count as u64, Ordering::AcqRel);
    REJECTION_TERMINAL_BATCHES.fetch_add(1, Ordering::AcqRel);
    kprintln!(
        "km01: rejection overflow allocation unavailable; terminal containment identities={count}"
    );
}

fn overflow_disposition(table: bool, frame: PhysAddr) -> Option<frame::FrameRejectionKind> {
    let mut node = {
        let overflow = REJECTION_OVERFLOW.lock();
        if table {
            overflow.tables
        } else {
            overflow.frames
        }
    };
    while node != 0 {
        // SAFETY: nodes are leaked Vec allocations linked only after initialization and never
        // mutated or freed afterwards; `node` was read under the overflow lock.
        let entry = unsafe { &*(node as *const OverflowRejectionNode) };
        if let Some(found) = entry
            .entries
            .iter()
            .find(|candidate| candidate.used && candidate.frame == frame)
        {
            return Some(found.kind);
        }
        node = entry.next;
    }
    None
}

fn terminal_disposition(table: bool, frame: PhysAddr) -> Option<frame::FrameRejectionKind> {
    let terminal = TERMINAL_REJECTIONS.lock();
    let entries = if table {
        terminal.tables.get(..terminal.table_len).unwrap_or(&[])
    } else {
        terminal.frames.get(..terminal.frame_len).unwrap_or(&[])
    };
    entries
        .iter()
        .find(|entry| entry.used && entry.frame == frame)
        .map(|entry| entry.kind)
}

fn fixed_disposition(table: bool, frame: PhysAddr) -> Option<frame::FrameRejectionKind> {
    let fallback = REJECTION_FALLBACK.lock();
    let entries = if table {
        &fallback.tables
    } else {
        &fallback.frames
    };
    entries
        .iter()
        .find(|entry| entry.used && entry.frame == frame)
        .map(|entry| entry.kind)
}

/// Exact disposition recorded for a rejected table identity, including durable fallback storage.
pub(crate) fn rejected_table_disposition(frame: PhysAddr) -> Option<frame::FrameRejectionKind> {
    let in_records = {
        let ledger = LEDGER.lock();
        ledger.records.iter().find_map(|record| {
            record
                .rejected_tables
                .as_slice()
                .iter()
                .position(|candidate| candidate.0 == frame.0)
                .and_then(|index| record.rejected_tables.kind(index))
        })
    };
    if in_records.is_some() {
        return in_records;
    }
    fixed_disposition(true, frame)
        .or_else(|| overflow_disposition(true, frame))
        .or_else(|| terminal_disposition(true, frame))
}

/// Exact disposition recorded for a rejected ordinary-frame identity, including durable fallback.
pub(crate) fn rejected_frame_disposition(frame: PhysAddr) -> Option<frame::FrameRejectionKind> {
    let in_records = {
        let ledger = LEDGER.lock();
        ledger.records.iter().find_map(|record| {
            record
                .rejected_frames
                .as_slice()
                .iter()
                .position(|candidate| candidate.0 == frame.0)
                .and_then(|index| record.rejected_frames.kind(index))
        })
    };
    if in_records.is_some() {
        return in_records;
    }
    fixed_disposition(false, frame)
        .or_else(|| overflow_disposition(false, frame))
        .or_else(|| terminal_disposition(false, frame))
}

/// True when the quarantine ledger records this ordinary frame as retained exclusive ownership.
pub(crate) fn frame_retained_by_quarantine(frame: frame::PhysAddr) -> bool {
    rejected_frame_disposition(PhysAddr(frame.0)).is_some_and(|kind| kind.is_retained())
}

/// Number of complete batches retained by terminal containment after overflow allocation failure.
pub(crate) fn terminal_rejection_batches() -> u64 {
    REJECTION_TERMINAL_BATCHES.load(Ordering::Acquire)
}

/// Deterministic selftest hook: fail the next durable overflow allocation once.
pub(crate) fn test_arm_rejection_overflow_allocation_failure() {
    TEST_FAIL_REJECTION_OVERFLOW.store(true, Ordering::Release);
}

pub(crate) fn test_disarm_rejection_overflow_allocation_failure() {
    TEST_FAIL_REJECTION_OVERFLOW.store(false, Ordering::Release);
}

/// Failed records that did not fit in the fixed ledger slots and were deliberately retained
/// outside a ledger slot.
pub fn overflow_records() -> u64 {
    OVERFLOW_RECORDS.load(Ordering::Acquire)
}

/// Data frames held by overflowed records; they remain allocated in the frame layer.
pub fn overflow_frames() -> u64 {
    OVERFLOW_FRAMES.load(Ordering::Acquire)
}

/// Page-table frames held by overflowed records; they remain allocated in the frame layer.
pub fn overflow_tables() -> u64 {
    OVERFLOW_TABLES.load(Ordering::Acquire)
}

/// Roots held by overflowed root records; they remain allocated in the frame layer.
pub fn overflow_roots() -> u64 {
    OVERFLOW_ROOTS.load(Ordering::Acquire)
}

/// Root teardown attempts refused before any unowned tree traversal.
#[allow(dead_code)]
pub fn refused_root_teardowns() -> u64 {
    REFUSED_ROOT_TEARDOWNS.load(Ordering::Acquire)
}

/// Refused-root records that overflowed the fixed refusal ledger.
#[allow(dead_code)]
pub fn overflow_refused_roots() -> u64 {
    OVERFLOW_REFUSED_ROOTS.load(Ordering::Acquire)
}

/// True when `object` has a retained mapping grant in the quarantine ledger.
pub(crate) fn has_quarantined_mapping(object: &Arc<MemObject>) -> bool {
    if OVERFLOW_RECORDS.load(Ordering::Acquire) != 0 {
        return true;
    }
    let ledger = LEDGER.lock();
    ledger
        .records
        .iter()
        .filter_map(|record| record.mappings.as_ref())
        .any(|mappings| {
            mappings
                .iter()
                .any(|mapping| Arc::ptr_eq(&mapping.object, object))
        })
}

/// Retain a failed unmap/capture record without allocating.
pub(crate) fn quarantine_unmap(
    frames: Vec<u64>,
    mappings: Vec<ObjectMapping>,
    mut tables: QuarantinedTables,
) {
    let tables = tables.take_tables();
    let frame_count = u64::try_from(frames.len()).unwrap_or(u64::MAX);
    let table_count = u64::try_from(tables.len()).unwrap_or(u64::MAX);
    let mapping_count = mappings.len();
    if frame_count == 0 && table_count == 0 && mapping_count == 0 {
        return;
    }
    QUARANTINED_FRAMES.fetch_add(frame_count, Ordering::AcqRel);
    QUARANTINED_TABLES.fetch_add(table_count, Ordering::AcqRel);
    QUARANTINED_RANGES.fetch_add(1, Ordering::AcqRel);
    let record = QuarantineRecord {
        frames: (!frames.is_empty()).then_some(frames),
        capture_frames: PageList::new(),
        mappings: (!mappings.is_empty()).then_some(mappings),
        tables,
        detached_tables: None,
        rejected_tables: frame::RejectedTableBatch::new(),
        rejected_frames: frame::RejectedFrameBatch::new(),
    };
    store_record(record, frame_count, table_count);
}

/// Retain capture data frames whose unmap or completion was unconfirmed.
pub(crate) fn quarantine_capture_frames(frames: PageList) {
    let frame_count = u64::try_from(frames.len()).unwrap_or(u64::MAX);
    if frame_count == 0 {
        return;
    }
    QUARANTINED_FRAMES.fetch_add(frame_count, Ordering::AcqRel);
    QUARANTINED_RANGES.fetch_add(1, Ordering::AcqRel);
    let record = QuarantineRecord {
        frames: None,
        capture_frames: frames,
        mappings: None,
        tables: DetachedTables::empty(),
        detached_tables: None,
        rejected_tables: frame::RejectedTableBatch::new(),
        rejected_frames: frame::RejectedFrameBatch::new(),
    };
    store_record(record, frame_count, 0);
}

/// Retain a page-table frame whose exceptional transition was moved into terminal quarantine.
pub(crate) fn quarantine_exceptional_table(frame: PhysAddr) -> bool {
    quarantine_table_disposition(frame, frame::FrameRejectionKind::Retained)
}

/// Move one table-owned frame into terminal quarantine and record its exact disposition.
pub(crate) fn quarantine_table_disposition(
    frame: PhysAddr,
    kind: frame::FrameRejectionKind,
) -> bool {
    let physical = frame::PhysAddr(frame.0);
    if !frame::quarantine_table_frame(physical) {
        return false;
    }
    let mut batch = frame::RejectedTableBatch::new();
    let _ = batch.push(physical, kind);
    quarantine_rejected_tables(batch);
    true
}

/// Classify and preserve a failed construction-unwind identity without claiming allocator
/// ownership for errors that prove the frame was not exclusively allocated.
pub(crate) fn quarantine_failed_unlinked(frame: PhysAddr, error: frame::FreeError) -> bool {
    let kind = match error {
        frame::FreeError::FaultInjection => frame::FrameRejectionKind::RetainedInjected,
        frame::FreeError::TableOwned => frame::FrameRejectionKind::NotDetached,
        frame::FreeError::ReleasedUnnormalized => frame::FrameRejectionKind::ReleasedUnnormalized,
        frame::FreeError::OutOfRange | frame::FreeError::DoubleFree => {
            frame::FrameRejectionKind::NotAllocated(error)
        }
    };
    quarantine_table_disposition(frame, kind)
}

/// Retain one bounded batch of table frames rejected by allocator release.
///
/// The batch is fixed inline storage owned by the caller; recording it performs no heap
/// allocation and the caller invokes this only after releasing the frame locks. Only identities
/// classified `Retained`/`RetainedInjected` count as quarantined physical tables; invalid,
/// already-free, duplicate and non-detached identities are recorded with their exact dispositions
/// without inflating retained ownership.
pub(crate) fn quarantine_rejected_tables(batch: frame::RejectedTableBatch) {
    let total = u64::try_from(batch.len()).unwrap_or(u64::MAX);
    if total == 0 {
        return;
    }
    let retained = u64::try_from(batch.retained_len()).unwrap_or(u64::MAX);
    REJECTED_TABLE_IDENTITIES.fetch_add(total, Ordering::AcqRel);
    if retained > 0 {
        QUARANTINED_TABLES.fetch_add(retained, Ordering::AcqRel);
        QUARANTINED_RANGES.fetch_add(1, Ordering::AcqRel);
    }
    let record = QuarantineRecord {
        frames: None,
        capture_frames: PageList::new(),
        mappings: None,
        tables: DetachedTables::empty(),
        detached_tables: None,
        rejected_tables: batch,
        rejected_frames: frame::RejectedFrameBatch::new(),
    };
    store_record(record, 0, retained);
}

/// Retain one bounded batch of ordinary frames rejected by `free_batch` with exact dispositions.
pub(crate) fn quarantine_rejected_frames(batch: frame::RejectedFrameBatch) {
    let total = u64::try_from(batch.len()).unwrap_or(u64::MAX);
    if total == 0 {
        return;
    }
    let retained = u64::try_from(batch.retained_len()).unwrap_or(u64::MAX);
    REJECTED_FRAME_IDENTITIES.fetch_add(total, Ordering::AcqRel);
    if retained > 0 {
        QUARANTINED_FRAMES.fetch_add(retained, Ordering::AcqRel);
        QUARANTINED_RANGES.fetch_add(1, Ordering::AcqRel);
    }
    let record = QuarantineRecord {
        frames: None,
        capture_frames: PageList::new(),
        mappings: None,
        tables: DetachedTables::empty(),
        detached_tables: None,
        rejected_tables: frame::RejectedTableBatch::new(),
        rejected_frames: batch,
    };
    store_record(record, retained, 0);
}

/// Retain unresolved fresh-transaction frames under durable per-identity ownership.
///
/// Each chunk is one bounded inline rejection batch; overflow beyond the fixed fallback is moved
/// to the same durable overflow/terminal tiers as allocator rejections without allocating in the
/// frame-lock critical section.
pub(crate) fn quarantine_retained_rollback(frames: &[frame::PhysAddr]) {
    for chunk in frames.chunks(frame::FREE_BATCH_CAPACITY) {
        let mut batch = frame::RejectedFrameBatch::new();
        for physical in chunk {
            let _ = batch.push(*physical, frame::FrameRejectionKind::Retained);
        }
        quarantine_rejected_frames(batch);
    }
}

/// Retain detached page-table frames whose completion failed.
pub(crate) fn quarantine_tables(tables: DetachedTables) {
    let table_count = u64::try_from(tables.len()).unwrap_or(u64::MAX);
    if table_count == 0 {
        return;
    }
    QUARANTINED_TABLES.fetch_add(table_count, Ordering::AcqRel);
    QUARANTINED_RANGES.fetch_add(1, Ordering::AcqRel);
    let record = QuarantineRecord {
        frames: None,
        capture_frames: PageList::new(),
        mappings: None,
        tables,
        detached_tables: None,
        rejected_tables: frame::RejectedTableBatch::new(),
        rejected_frames: frame::RejectedFrameBatch::new(),
    };
    store_record(record, 0, table_count);
}

fn store_record(record: QuarantineRecord, frame_count: u64, table_count: u64) {
    let mut ledger = LEDGER.lock();
    if let Some(slot) = ledger.records.iter_mut().find(|slot| slot.is_free()) {
        *slot = record;
        return;
    }
    drop(ledger);
    let overflow = OVERFLOW_RECORDS.fetch_add(1, Ordering::AcqRel);
    OVERFLOW_FRAMES.fetch_add(frame_count, Ordering::AcqRel);
    OVERFLOW_TABLES.fetch_add(table_count, Ordering::AcqRel);
    // Rejected dispositions are inline batches whose storage would vanish with a forgotten stack
    // record. Move the complete batch into fixed fallback capacity when it all fits, otherwise
    // into a durable heap overflow node, and finally into terminal containment if allocation is
    // unavailable. No identity or disposition is discarded on the overflow path.
    let allocation_free = rejection_allocation_free();
    if !record.rejected_tables.is_empty() {
        let stored = store_fixed_tables(&record.rejected_tables);
        if stored < record.rejected_tables.len() {
            if allocation_free {
                terminal_store_tables(&record.rejected_tables, stored);
            } else {
                match overflow_table_entries(&record.rejected_tables, stored)
                    .and_then(|entries| push_rejection_overflow(true, entries))
                {
                    Ok(()) => {}
                    Err(()) => terminal_store_tables(&record.rejected_tables, stored),
                }
            }
        }
    }
    if !record.rejected_frames.is_empty() {
        let stored = store_fixed_frames(&record.rejected_frames);
        if stored < record.rejected_frames.len() {
            if allocation_free {
                terminal_store_frames(&record.rejected_frames, stored);
            } else {
                match overflow_frame_entries(&record.rejected_frames, stored)
                    .and_then(|entries| push_rejection_overflow(false, entries))
                {
                    Ok(()) => {}
                    Err(()) => terminal_store_frames(&record.rejected_frames, stored),
                }
            }
        }
    }
    // Deliberately leak the owned record: dropping the vectors would release their backing
    // storage and dropping mappings would drop client references, while the physical frames are
    // still owned and must never return to the allocator.
    core::mem::forget(record);
    if overflow == 0 {
        kprintln!(
            "km01: quarantine record table full; retaining overflow frames={frame_count} tables={table_count}"
        );
    }
}

/// Retain a full address-space tree whose root was not proven quiescent.
pub(crate) fn quarantine_root(root: PhysAddr, table_count: u64) {
    quarantine_root_with_completeness(root, table_count, true);
}

fn quarantine_root_with_completeness(root: PhysAddr, table_count: u64, complete: bool) {
    if !complete {
        INCOMPLETE_ROOT_COUNTS.fetch_add(1, Ordering::AcqRel);
    }
    QUARANTINED_ROOTS.fetch_add(1, Ordering::AcqRel);
    QUARANTINED_TABLES.fetch_add(table_count, Ordering::AcqRel);
    let mut ledger = LEDGER.lock();
    if let Some(slot) = ledger.roots.iter_mut().find(|slot| slot.is_free()) {
        *slot = RootRecord {
            root,
            tables: table_count,
            complete,
        };
        return;
    }
    drop(ledger);
    let overflow = OVERFLOW_ROOTS.fetch_add(1, Ordering::AcqRel);
    OVERFLOW_TABLES.fetch_add(table_count, Ordering::AcqRel);
    if overflow == 0 {
        kprintln!(
            "km01: quarantine root table full; retaining root={:#x} tables={table_count} complete={complete}",
            root.0
        );
    }
}

/// Retain a partially detached root tree plus the exact frames already detached from it.
fn quarantine_root_with_frames(
    root: PhysAddr,
    remaining_tables: u64,
    complete: bool,
    detached: Vec<PhysAddr>,
) {
    if !complete {
        INCOMPLETE_ROOT_COUNTS.fetch_add(1, Ordering::AcqRel);
    }
    let detached_count = u64::try_from(detached.len()).unwrap_or(u64::MAX);
    QUARANTINED_ROOTS.fetch_add(1, Ordering::AcqRel);
    QUARANTINED_TABLES.fetch_add(
        remaining_tables.saturating_add(detached_count),
        Ordering::AcqRel,
    );
    let stored = {
        let mut ledger = LEDGER.lock();
        if let Some(slot) = ledger.roots.iter_mut().find(|slot| slot.is_free()) {
            *slot = RootRecord {
                root,
                tables: remaining_tables,
                complete,
            };
            true
        } else {
            false
        }
    };
    if !stored {
        let overflow = OVERFLOW_ROOTS.fetch_add(1, Ordering::AcqRel);
        OVERFLOW_TABLES.fetch_add(remaining_tables, Ordering::AcqRel);
        if overflow == 0 {
            kprintln!(
                "km01: quarantine root table full; retaining root={:#x} tables={remaining_tables}",
                root.0
            );
        }
    }
    if detached.is_empty() {
        return;
    }
    let record = QuarantineRecord {
        frames: None,
        capture_frames: PageList::new(),
        mappings: None,
        tables: DetachedTables::empty(),
        detached_tables: Some(detached),
        rejected_tables: frame::RejectedTableBatch::new(),
        rejected_frames: frame::RejectedFrameBatch::new(),
    };
    store_record(record, 0, detached_count);
}

/// Unforgeable allocator-release authority created only inside this module after validated
/// completion or whole-root retirement. The type name is visible to the frame allocator for its
/// type-checked release API; its field is private so no other module can construct it.
pub(crate) struct TableReleaseAuthority {
    context: frame::RetirementTraceContext,
}

impl TableReleaseAuthority {
    fn new(context: frame::RetirementTraceContext) -> Self {
        Self { context }
    }

    pub(crate) const fn trace_context(&self) -> frame::RetirementTraceContext {
        self.context
    }
}

fn release_authorized_frames(authority: &TableReleaseAuthority, frames: &[PhysAddr]) -> usize {
    if frames.is_empty() {
        return 0;
    }
    // Hardware completion alone is not sufficient for software page-table readers: a walker may
    // have retained a child-table physical address across the shootdown interrupt. Drain A01
    // readers after architectural completion and before any detached table enters the allocator.
    crate::memory::table_reader::quiesce_readers_with_context(authority.trace_context());
    let mut freed = 0usize;
    let mut rejected = 0usize;
    let mut batch = [frame::PhysAddr(0); frame::TABLE_RELEASE_BATCH];
    for chunk in frames.chunks(frame::TABLE_RELEASE_BATCH) {
        let count = chunk.len();
        for (slot, frame) in batch.iter_mut().zip(chunk.iter()) {
            *slot = frame::PhysAddr(frame.0);
        }
        let Some(slice) = batch.get(..count) else {
            // The chunk size equals the fixed batch capacity; any short slice is still bounded.
            rejected = rejected.saturating_add(count);
            continue;
        };
        let (batch_freed, batch_rejected) = frame::release_table_frames(authority, slice);
        freed = freed.saturating_add(batch_freed);
        let batch_len = batch_rejected.len();
        if batch_len > 0 {
            rejected = rejected.saturating_add(batch_len);
            // Quarantine happens here, after `release_table_frames` has released both frame
            // locks; rejection storage is fixed inline and never allocates.
            quarantine_rejected_tables(batch_rejected);
        }
    }
    if freed > 0 {
        paging::note_page_table_frames_released(freed as u64);
    }
    if rejected > 0 {
        paging::note_table_release_failures(rejected as u64);
    }
    freed
}

/// Opaque failure guard: failed completion moves tables here, and dropping it accounts them in
/// the quarantine ledger. It cannot be rebound into a new removal or released.
#[must_use]
pub(crate) struct QuarantinedTables {
    tables: Option<DetachedTables>,
    lease: Option<RootLease<'static>>,
}

impl QuarantinedTables {
    fn from_parts(tables: DetachedTables, lease: Option<RootLease<'static>>) -> Self {
        Self {
            tables: Some(tables),
            lease,
        }
    }

    pub(crate) fn empty() -> Self {
        Self {
            tables: Some(DetachedTables::empty()),
            lease: None,
        }
    }

    fn take_tables(&mut self) -> DetachedTables {
        self.tables.take().unwrap_or_else(DetachedTables::empty)
    }
}

impl Drop for QuarantinedTables {
    fn drop(&mut self) {
        if let Some(tables) = self.tables.take() {
            quarantine_tables(tables);
        }
        self.lease.take();
    }
}

/// Successful completion owner. It can only be produced by [`PendingTableRetirement::complete`]
/// after the operation's own architectural invalidation succeeded. Release consumes it; dropping
/// it without release quarantines and accounts the retained frames.
#[must_use]
pub(crate) struct ConfirmedTables {
    tables: Option<DetachedTables>,
    lease: Option<RootLease<'static>>,
    operation: u64,
}

impl ConfirmedTables {
    fn new(tables: DetachedTables, lease: RootLease<'static>, operation: u64) -> Self {
        Self {
            tables: Some(tables),
            lease: Some(lease),
            operation,
        }
    }

    /// Consume the confirmed owner and release every frame exactly once.
    pub(crate) fn release(mut self) -> usize {
        let Some(tables) = self.tables.take() else {
            return 0;
        };
        let context = frame::RetirementTraceContext::new(
            tables.root().map_or(0, |root| root.0),
            tables.identity(),
            self.operation,
        );
        let authority = TableReleaseAuthority::new(context);
        let released = tables
            .consume(|frames| release_authorized_frames(&authority, frames))
            .unwrap_or(0);
        self.lease.take();
        released
    }
}

impl Drop for ConfirmedTables {
    fn drop(&mut self) {
        if let Some(tables) = self.tables.take() {
            ABANDONED_TABLE_RETIREMENTS.fetch_add(1, Ordering::AcqRel);
            quarantine_tables(tables);
        }
        self.lease.take();
    }
}

/// Resolution of one pending table retirement.
#[must_use]
pub(crate) enum TableCompletion {
    /// The operation's own architectural completion succeeded; the frames may be consumed.
    Released(ConfirmedTables),
    /// Completion failed or was rejected before any release; drop or merge into quarantine.
    Failed(QuarantinedTables),
}

/// Private binding derived internally from a sealed removal owner.
#[derive(Clone, Copy, Debug)]
struct RemovalRequest {
    root: u64,
    incarnation: u64,
    operation: u64,
    start: u64,
    len: u64,
}

/// Re-export the address-space guarded removal owner; its collection and raw mapper remain
/// private to `memory::aspace`.
pub(crate) use crate::memory::aspace::RemovalOwner;

/// Account an abandoned/owner failure and return a terminal quarantine guard.
pub(crate) fn abandon_owner(
    tables: Option<DetachedTables>,
    lease: Option<RootLease<'static>>,
) -> QuarantinedTables {
    ABANDONED_TABLE_RETIREMENTS.fetch_add(1, Ordering::AcqRel);
    QuarantinedTables::from_parts(tables.unwrap_or_else(DetachedTables::empty), lease)
}

/// Validate a sealed owner proof, assign the checked operation id and derive its internal request.
#[allow(clippy::result_large_err)] // the failure guard owns the collection without allocating
pub(crate) fn pending_from_sealed(
    sealed: SealedRemoval,
) -> Result<PendingTableRetirement, QuarantinedTables> {
    let (mut tables, lease, root, incarnation, operation) = sealed.into_parts();
    let root_bits = root.0;
    let identity = incarnation.raw();
    let binding_ok = root_bits != 0
        && identity != 0
        && operation != 0
        && ROOT_LIFECYCLE.validate_active_binding(root_bits, incarnation)
        && lease.root() == root_bits
        && lease.incarnation() == incarnation
        && tables.root() == Some(root)
        && tables.identity() == identity
        && !tables.is_failed()
        && tables.seal();
    if !binding_ok {
        return Err(QuarantinedTables::from_parts(tables, Some(lease)));
    }
    let Some((start, len)) = tables.completion_range() else {
        return Err(QuarantinedTables::from_parts(tables, Some(lease)));
    };
    if start == 0 || len == 0 {
        return Err(QuarantinedTables::from_parts(tables, Some(lease)));
    }
    Ok(PendingTableRetirement {
        lease: Some(lease),
        tables: Some(tables),
        request: RemovalRequest {
            root: root_bits,
            incarnation: identity,
            operation,
            start,
            len,
        },
    })
}

/// Sealed single-use owner that drives its own architectural completion and release/quarantine
/// transition. It cannot be labeled externally or resolved by a caller-supplied receipt.
#[must_use]
pub(crate) struct PendingTableRetirement {
    lease: Option<RootLease<'static>>,
    tables: Option<DetachedTables>,
    request: RemovalRequest,
}

impl PendingTableRetirement {
    /// Drive the actual architectural shootdown for the sealed request and resolve exactly once.
    #[track_caller]
    pub(crate) fn complete(mut self) -> TableCompletion {
        let request = self.request;
        let Some(tables) = self.tables.take() else {
            return TableCompletion::Failed(self.fail_guard());
        };
        let Some(lease) = self.lease.take() else {
            return TableCompletion::Failed(QuarantinedTables::from_parts(tables, None));
        };
        let binding_matches = lease.root() == request.root
            && lease.incarnation().raw() == request.incarnation
            && ROOT_LIFECYCLE.validate_active_binding(
                request.root,
                RootIncarnation::from_raw(request.incarnation),
            )
            && request.operation != 0
            && request.len != 0
            && tables.is_sealed()
            && tables.root() == Some(PhysAddr(request.root))
            && tables.identity() == request.incarnation
            && tables.completion_range() == Some((request.start, request.len));
        if binding_matches
            && tables_is_nonempty_or_clean(&tables)
            && frame::retirement_trace_enabled()
            && TEST_RELEASE_BEFORE_ACK.swap(false, Ordering::AcqRel)
        {
            // Negative control only: model the forbidden implementation that recycles detached
            // tables inside finish() before waiting for the remote acknowledgement. The normal
            // path below is unchanged; this branch is armed solely by the final regression.
            let context = frame::RetirementTraceContext::new(
                request.root,
                request.incarnation,
                request.operation,
            );
            let _scope = frame::enter_retirement_trace_context(context);
            frame::record_retirement_event(
                context,
                frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
                frame::RetirementEventKind::RemovalPublished,
                request.start,
            );
            let confirmed = ConfirmedTables::new(tables, lease, request.operation);
            let _ = confirmed.release();
            let _ = crate::sched::smp::shootdown::flush_range_for_root(
                request.root,
                request.start,
                request.len,
            );
            return TableCompletion::Failed(QuarantinedTables::empty());
        }
        let completed = if binding_matches && tables_is_nonempty_or_clean(&tables) {
            let context = frame::RetirementTraceContext::new(
                request.root,
                request.incarnation,
                request.operation,
            );
            let _scope = frame::enter_retirement_trace_context(context);
            frame::record_retirement_event(
                context,
                frame::PhysAddr(frame::RETIREMENT_TRACE_RANGE_FRAME),
                frame::RetirementEventKind::RemovalPublished,
                request.start,
            );
            crate::sched::smp::shootdown::flush_range_for_root(
                request.root,
                request.start,
                request.len,
            )
        } else {
            false
        };
        if completed {
            TableCompletion::Released(ConfirmedTables::new(tables, lease, request.operation))
        } else {
            TableCompletion::Failed(QuarantinedTables::from_parts(tables, Some(lease)))
        }
    }

    /// Abandon the sealed removal without invoking completion; accounted as abandonment and
    /// returned into a quarantine guard so callers can merge it with payload quarantine.
    pub(crate) fn abandon(mut self) -> QuarantinedTables {
        ABANDONED_TABLE_RETIREMENTS.fetch_add(1, Ordering::AcqRel);
        QuarantinedTables::from_parts(
            self.tables.take().unwrap_or_else(DetachedTables::empty),
            self.lease.take(),
        )
    }

    fn fail_guard(&mut self) -> QuarantinedTables {
        ABANDONED_TABLE_RETIREMENTS.fetch_add(1, Ordering::AcqRel);
        QuarantinedTables::from_parts(
            self.tables.take().unwrap_or_else(DetachedTables::empty),
            self.lease.take(),
        )
    }
}

fn tables_is_nonempty_or_clean(tables: &DetachedTables) -> bool {
    // An empty bound removal whose declared range is nonempty is valid for payload completion;
    // a nonempty detached collection must have recorded coverage equal to its completion range.
    tables.is_empty() || tables.removed_range().is_some()
}

impl Drop for PendingTableRetirement {
    fn drop(&mut self) {
        if self.tables.is_some() || self.lease.is_some() {
            ABANDONED_TABLE_RETIREMENTS.fetch_add(1, Ordering::AcqRel);
            if let Some(tables) = self.tables.take() {
                quarantine_tables(tables);
            }
            self.lease.take();
        }
    }
}

/// Record a refused root teardown without touching storage that may no longer be owned.
fn record_refused_root(root: PhysAddr, incarnation: RootIncarnation) {
    REFUSED_ROOT_TEARDOWNS.fetch_add(1, Ordering::AcqRel);
    QUARANTINED_ROOTS.fetch_add(1, Ordering::AcqRel);
    let stored = {
        let mut ledger = LEDGER.lock();
        if let Some(slot) = ledger.refused.iter_mut().find(|slot| !slot.used) {
            *slot = RefusedRootRecord {
                root: root.0,
                incarnation: incarnation.raw(),
                used: true,
            };
            true
        } else {
            false
        }
    };
    if !stored {
        let overflow = OVERFLOW_REFUSED_ROOTS.fetch_add(1, Ordering::AcqRel);
        if overflow == 0 {
            kprintln!(
                "km01: refused root ledger full; retained refusal root={:#x} incarnation={:#x}",
                root.0,
                incarnation.raw()
            );
        }
    }
}

/// Whole-root destruction, exclusive retirement proof and private tree walk.
const USER_ROOT_ENTRIES: usize = 256;

/// Authority proving a live-to-detached transition belongs to an exclusive retirement marker.
///
/// The field is private to this module; only the validated root-retirement context constructs
/// one, and `frame` requires it for teardown detachment.
pub(crate) struct RetirementDetachAuthority<'a> {
    _retirement: &'a Retirement<'a>,
    context: frame::RetirementTraceContext,
}

impl RetirementDetachAuthority<'_> {
    pub(crate) const fn trace_context(&self) -> frame::RetirementTraceContext {
        self.context
    }
}

/// Private validated context for counting and detaching the tree owned by one exclusive root
/// retirement marker.
///
/// The root and bounds are derived here from the retirement marker, acceptance and accounting
/// stay inside this module, and paging's walker receives only a borrow of this context.
pub(crate) struct RootRetirementContext<'a> {
    root: PhysAddr,
    authority: RetirementDetachAuthority<'a>,
    detached: Vec<PhysAddr>,
}

impl<'a> RootRetirementContext<'a> {
    fn new(retirement: &'a Retirement<'a>) -> Self {
        Self::new_with_operation(retirement, 0)
    }

    fn new_with_operation(retirement: &'a Retirement<'a>, operation: u64) -> Self {
        let root = PhysAddr(retirement.root());
        let context =
            frame::RetirementTraceContext::new(root.0, retirement.incarnation().raw(), operation)
                .with_subject(root.0);
        Self {
            root,
            authority: RetirementDetachAuthority {
                _retirement: retirement,
                context,
            },
            detached: Vec::new(),
        }
    }

    pub(crate) fn root(&self) -> PhysAddr {
        self.root
    }

    pub(crate) fn root_entries(&self) -> usize {
        USER_ROOT_ENTRIES
    }

    /// Reserve one detached identity before the walker clears the parent link.
    pub(crate) fn reserve_detached_identity(&mut self) -> bool {
        self.detached.try_reserve(1).is_ok()
    }

    /// Accept one child frame detached by the walker: mark it detached and account for it.
    ///
    /// The unlinked frame identity is always pushed into the already-reserved collection, even
    /// if the allocator's live->detached state transition failed; the return value then makes
    /// the walk incomplete so the caller quarantines the root and every recorded identity.
    pub(crate) fn accept_detached(&mut self, child: PhysAddr) -> paging::DetachStep {
        let marked =
            frame::mark_table_detached(&self.authority, frame::PhysAddr(child.0)).is_some();
        self.detached.push(child);
        if !marked {
            return paging::DetachStep::Incomplete;
        }
        if test_partial_detach_failure(self.detached.len()) {
            paging::DetachStep::Halt
        } else {
            paging::DetachStep::Continue
        }
    }

    fn reserve_detached(&mut self, capacity: usize) -> bool {
        self.detached.try_reserve_exact(capacity).is_ok()
    }

    fn mark_root_detached(&self) -> bool {
        frame::mark_table_detached(&self.authority, frame::PhysAddr(self.root.0)).is_some()
    }

    fn into_detached(self) -> Vec<PhysAddr> {
        self.detached
    }
}

fn root_unreferenced(retirement: &Retirement<'_>) -> bool {
    let aligned = retirement.root() & !(frame::PAGE_SIZE - 1);
    if aligned == 0 || aligned != retirement.root() {
        return false;
    }
    if paging::kernel_root().is_some_and(|kernel| (kernel.0 & !(frame::PAGE_SIZE - 1)) == aligned) {
        return false;
    }
    retirement.root_inactive()
}

/// True only when the retirement root has no CPU, switch, borrow or lease reference and is a
/// canonical non-kernel root safe for table and payload teardown.
pub(crate) fn retirement_root_unreferenced(retirement: &Retirement<'_>) -> bool {
    root_unreferenced(retirement)
}

fn quarantine_active_root_for_encoding<E: Encoding>(retirement: &Retirement<'_>) {
    let root = PhysAddr(retirement.root());
    let root_bits = root.0;
    let canonical = root_bits != 0
        && root_bits.is_multiple_of(frame::PAGE_SIZE)
        && root_bits <= E::PHYS_ADDR_MASK;
    let kernel_conflict = paging::kernel_root().is_some_and(|kernel| kernel.0 == root_bits);
    if !canonical || kernel_conflict {
        record_refused_root(root, retirement.incarnation());
        return;
    }
    let context = RootRetirementContext::new(retirement);
    let count = paging::count_user_table_tree::<E>(&context);
    quarantine_root_with_completeness(root, count.tables, count.complete);
}

/// Account an active retirement root whose mapped payload and tree are retained with the owner.
pub(crate) fn quarantine_address_space_root(retirement: &Retirement<'_>) {
    #[cfg(target_arch = "x86_64")]
    quarantine_active_root_for_encoding::<raven_rmm::X86_64Encoding>(retirement);
    #[cfg(target_arch = "aarch64")]
    quarantine_active_root_for_encoding::<raven_rmm::Aarch64Encoding>(retirement);
}

/// Account a root destruction that cannot present an owned retirement token.
pub(crate) fn quarantine_refused_root(root: u64, incarnation: RootIncarnation) {
    record_refused_root(PhysAddr(root), incarnation);
}

fn retire_root_translations(root: PhysAddr) {
    #[cfg(target_arch = "aarch64")]
    {
        let _ = crate::arch::mmu::retire_user_root(root.0);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = root;
    }
}

fn free_user_tables_generic<E: Encoding>(
    root: PhysAddr,
    incarnation: RootIncarnation,
    pending: Option<Retirement<'_>>,
) {
    let root_bits = root.0;
    let canonical = root_bits != 0
        && root_bits.is_multiple_of(frame::PAGE_SIZE)
        && root_bits <= E::PHYS_ADDR_MASK;
    let kernel_conflict = paging::kernel_root().is_some_and(|kernel| kernel.0 == root_bits);
    if !canonical || kernel_conflict {
        record_refused_root(root, incarnation);
        return;
    }
    let retirement = match pending {
        Some(retirement) => retirement,
        None => match ROOT_LIFECYCLE.begin_retirement(root_bits, incarnation) {
            Ok(retirement) => retirement,
            Err(_) => {
                record_refused_root(root, incarnation);
                return;
            }
        },
    };
    if retirement.root() != root_bits || retirement.incarnation() != incarnation {
        record_refused_root(root, incarnation);
        return;
    }
    if retirement.had_borrows() {
        retirement.wait_for_deferred_reclamation();
    }
    let operation = next_retirement_operation().unwrap_or(0);
    let mut context = RootRetirementContext::new_with_operation(&retirement, operation);
    let validated = context.root();
    retirement.wait_for_departure();
    if !root_unreferenced(&retirement) {
        let count = paging::count_user_table_tree::<E>(&context);
        quarantine_root_with_completeness(validated, count.tables, count.complete);
        return;
    }
    // Completed architectural root retirement before any detach or release.
    retire_root_translations(validated);
    let count = paging::count_user_table_tree::<E>(&context);
    if !count.complete {
        // An unreadable node conceals an unknown subtree; leave the complete tree attached and
        // retain the root without attempting any detach or release.
        quarantine_root_with_completeness(validated, count.tables, false);
        return;
    }
    let Ok(capacity) = usize::try_from(count.tables) else {
        quarantine_root(validated, count.tables);
        return;
    };
    if !context.reserve_detached(capacity) {
        quarantine_root(validated, count.tables);
        return;
    }
    let complete = paging::detach_user_subtree::<E>(&mut context);
    if !complete {
        let remaining = paging::count_user_table_tree::<E>(&context);
        let frames = context.into_detached();
        quarantine_root_with_frames(validated, remaining.tables, remaining.complete, frames);
        return;
    }
    if !context.mark_root_detached() {
        let remaining = paging::count_user_table_tree::<E>(&context);
        let frames = context.into_detached();
        quarantine_root_with_frames(validated, remaining.tables, remaining.complete, frames);
        return;
    }
    let mut frames = context.into_detached();
    frames.push(validated);
    let trace_context = frame::RetirementTraceContext::new(root_bits, incarnation.raw(), operation)
        .with_subject(root_bits);
    // Retire the old incarnation before the root frame can enter the allocator.
    ROOT_LIFECYCLE.finish_retirement(retirement);
    frame::record_retirement_event(
        trace_context,
        frame::PhysAddr(root_bits),
        frame::RetirementEventKind::RootRetired,
        operation,
    );
    let authority = TableReleaseAuthority::new(trace_context);
    let _ = release_authorized_frames(&authority, frames.as_slice());
}

/// Tear down one consumed address-space root. Only `AddressSpace::drop` can mint the token.
pub(crate) fn retire_address_space(teardown: RootTeardown) {
    let (root, incarnation) = teardown.into_parts();
    #[cfg(target_arch = "x86_64")]
    free_user_tables_generic::<raven_rmm::X86_64Encoding>(root, incarnation, None);
    #[cfg(target_arch = "aarch64")]
    free_user_tables_generic::<raven_rmm::Aarch64Encoding>(root, incarnation, None);
}

/// Tear down one consumed root whose destruction marker was already published before data
/// ownership was released. The stored marker preserves exactly-once retirement ownership.
pub(crate) fn retire_address_space_pending(
    teardown: RootTeardown,
    retirement: Retirement<'static>,
) {
    let (root, incarnation) = teardown.into_parts();
    #[cfg(target_arch = "x86_64")]
    free_user_tables_generic::<raven_rmm::X86_64Encoding>(root, incarnation, Some(retirement));
    #[cfg(target_arch = "aarch64")]
    free_user_tables_generic::<raven_rmm::Aarch64Encoding>(root, incarnation, Some(retirement));
}
