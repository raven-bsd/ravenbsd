// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Page-table retirement ownership and allocation-independent failure quarantine.
//!
//! A page-table frame has four explicit ownership phases:
//!
//! 1. **Attached** — linked from a live root and owned by the address space.
//! 2. **Detached but retained** — unlinked by the mapper into [`raven_rmm::DetachedTables`]; the
//!    frame is still allocated and may not be reused yet.
//! 3. **Completion-confirmed** — [`ConfirmedTables`] can only be constructed after the
//!    architecture translation completion succeeded. This is the only path that releases the
//!    frame through the physical allocator.
//! 4. **Reusable physical frame** — returned to the frame allocator after every CPU has
//!    acknowledged invalidation and the architecture ordering barriers completed.
//!
//! Failure is fail-stop: a failed completion moves the frames/tables/mappings into a fixed-size
//! static quarantine ledger. The ledger stores the already-owned vectors by move, so recording a
//! failure never allocates. If the fixed record table itself is exhausted, the owned record is
//! deliberately leaked (never freed), the frame ownership remains allocated in the frame layer,
//! and monotonic overflow counters record the event. No failed record is discarded and no
//! quarantined frame can re-enter the allocator. Recovery requires a reboot; a stale translation
//! cannot be proven gone by retrying only part of the operation.
//!
//! Resource bounds: [`QUARANTINE_RECORD_SLOTS`] records, each with an inline
//! [`raven_rmm::DetachedTables`] capacity of [`raven_rmm::DETACHED_TABLES_CAPACITY`] frames; the
//! frame and mapping vectors are the caller's pre-existing operation storage and are moved, not
//! copied. Up to [`QUARANTINE_ROOT_SLOTS`] destroyed roots are recorded separately. Overflow is
//! bounded only by the frames that were already owned by the failed operation.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use raven_kmem::Shared as Arc;
use raven_rmm::{DetachedTables, PhysAddr};

use crate::kprintln;
use crate::memory::paging;
use crate::memory::uspace::ObjectMapping;
use crate::process::handle::MemObject;

/// Fixed quarantine record slots. No heap allocation is needed to record a failure.
pub(crate) const QUARANTINE_RECORD_SLOTS: usize = 48;
/// Fixed quarantined-root slots for failed address-space destruction.
pub(crate) const QUARANTINE_ROOT_SLOTS: usize = 16;

/// One failed unmap or capture retirement retained for the lifetime of the boot.
struct QuarantineRecord {
    frames: Option<Vec<u64>>,
    mappings: Option<Vec<ObjectMapping>>,
    tables: DetachedTables,
}

impl QuarantineRecord {
    const fn new() -> Self {
        Self {
            frames: None,
            mappings: None,
            tables: DetachedTables::new(),
        }
    }

    fn is_free(&self) -> bool {
        self.frames.is_none() && self.mappings.is_none() && self.tables.is_empty()
    }
}

/// A root whose tree could not be proven quiescent when the address space was destroyed.
struct RootRecord {
    root: PhysAddr,
    tables: u64,
}

impl RootRecord {
    const fn new() -> Self {
        Self {
            root: PhysAddr(0),
            tables: 0,
        }
    }

    fn is_free(&self) -> bool {
        self.root.0 == 0 && self.tables == 0
    }
}

struct Ledger {
    records: [QuarantineRecord; QUARANTINE_RECORD_SLOTS],
    roots: [RootRecord; QUARANTINE_ROOT_SLOTS],
}

impl Ledger {
    const fn new() -> Self {
        Self {
            records: [const { QuarantineRecord::new() }; QUARANTINE_RECORD_SLOTS],
            roots: [const { RootRecord::new() }; QUARANTINE_ROOT_SLOTS],
        }
    }
}

static LEDGER: spin::Mutex<Ledger> = spin::Mutex::new(Ledger::new());

static QUARANTINED_FRAMES: AtomicU64 = AtomicU64::new(0);
static QUARANTINED_TABLES: AtomicU64 = AtomicU64::new(0);
static QUARANTINED_RANGES: AtomicU64 = AtomicU64::new(0);
static QUARANTINED_ROOTS: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_RECORDS: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_FRAMES: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_TABLES: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_ROOTS: AtomicU64 = AtomicU64::new(0);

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

/// True when `object` has a retained mapping grant in the quarantine ledger.
///
/// After an overflowed record the object set cannot be reconstructed from the fixed slots, so
/// callers conservatively treat every backing as quarantined until reboot.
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
    tables: DetachedTables,
) {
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
        mappings: (!mappings.is_empty()).then_some(mappings),
        tables,
    };
    store_record(record, frame_count, table_count);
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
        mappings: None,
        tables,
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
    QUARANTINED_ROOTS.fetch_add(1, Ordering::AcqRel);
    QUARANTINED_TABLES.fetch_add(table_count, Ordering::AcqRel);
    let mut ledger = LEDGER.lock();
    if let Some(slot) = ledger.roots.iter_mut().find(|slot| slot.is_free()) {
        *slot = RootRecord {
            root,
            tables: table_count,
        };
        return;
    }
    drop(ledger);
    let overflow = OVERFLOW_ROOTS.fetch_add(1, Ordering::AcqRel);
    OVERFLOW_TABLES.fetch_add(table_count, Ordering::AcqRel);
    if overflow == 0 {
        kprintln!(
            "km01: quarantine root table full; retaining root={:#x} tables={table_count}",
            root.0
        );
    }
}

/// A detached table collection whose architecture completion succeeded.
///
/// Construction is only possible through [`ConfirmedTables::confirm`] with a successful
/// completion, so releasing is a distinct, auditable ownership transition.
pub(crate) struct ConfirmedTables {
    tables: DetachedTables,
}

/// Disposition of a detached table collection after the completion decision.
pub(crate) enum TableCompletion {
    /// Completion succeeded; only this state may release frames.
    Confirmed(ConfirmedTables),
    /// Completion failed; the frames move back to the quarantine path.
    Retained(DetachedTables),
}

impl ConfirmedTables {
    /// Advance detached frames to completion-confirmed state or return them for retention.
    pub(crate) fn confirm(completed: bool, tables: DetachedTables) -> TableCompletion {
        if completed {
            TableCompletion::Confirmed(Self { tables })
        } else {
            TableCompletion::Retained(tables)
        }
    }

    /// Return every confirmed frame to the physical allocator in bounded batches.
    pub(crate) fn release(self) -> usize {
        paging::release_page_table_frames(self.tables.as_slice())
    }
}

/// Apply the completion disposition to detached frames.
///
/// Success releases exactly once through [`ConfirmedTables`]; failure moves the frames into the
/// allocation-independent quarantine ledger and returns zero released frames.
pub(crate) fn complete_tables(completed: bool, tables: DetachedTables) -> usize {
    match ConfirmedTables::confirm(completed, tables) {
        TableCompletion::Confirmed(confirmed) => confirmed.release(),
        TableCompletion::Retained(pending) => {
            quarantine_tables(pending);
            0
        }
    }
}
