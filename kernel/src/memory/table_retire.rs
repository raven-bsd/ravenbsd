// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Page-table retirement ownership and allocation-independent failure quarantine.
//!
//! A page-table frame has four explicit ownership phases:
//!
//! 1. **Attached** — linked from a live root and owned by the address space.
//! 2. **Detached but retained** — unlinked by the mapper into [`raven_rmm::DetachedTables`]; the
//!    frame is still allocated and may not be reused yet.
//! 3. **Pending retirement** — every removed collection is bound to its root identity,
//!    incarnation, removal operation and range/whole-root scope in [`PendingTableRetirement`].
//!    Only a validated opaque completion receipt resolves it; a matching failure or abandoned
//!    pending owner quarantines the frames with accounting.
//! 4. **Completion-confirmed / reusable** — [`ConfirmedTables`] can only be constructed by a
//!    validated successful receipt (or a quiesced whole-root retirement permit), and the
//!    allocator release entry accepts only the private [`AllocatorReleaseAuthority`] minted by
//!    this module.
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
use crate::memory::protect_complete::{
    CompletionError, FrameDisposition, RetirementRequest, RetirementScope, RetirementState,
    RootIdentity, TlbCompletion, current_completion_sequence,
};
use crate::memory::root_lifecycle::{ROOT_LIFECYCLE, RootIncarnation};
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
static NEXT_RETIREMENT_OPERATION: AtomicU64 = AtomicU64::new(0);
static ABANDONED_TABLE_RETIREMENTS: AtomicU64 = AtomicU64::new(0);

fn next_retirement_operation() -> u64 {
    NEXT_RETIREMENT_OPERATION
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1)
}

/// Number of pending table retirements dropped without an explicit completion decision.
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

/// Unforgeable allocator-release authority passed by validated table owners.
///
/// The field is private to this module, so no other kernel module can manufacture the token
/// accepted by `paging::release_page_table_frames`. One token is minted only after a validated
/// completion or after the whole-root quiescence protocol resolved its retirement request.
pub(crate) struct AllocatorReleaseAuthority {
    _private: (),
}

impl AllocatorReleaseAuthority {
    fn confirmed() -> Self {
        Self { _private: () }
    }

    fn whole_root() -> Self {
        Self { _private: () }
    }

    fn never_published() -> Self {
        Self { _private: () }
    }
}

/// Detached frames whose validated completion authorized release.
///
/// This type has no public constructor and is not `Clone`; it is produced only by
/// [`PendingTableRetirement::complete`] consuming a matching successful receipt.
pub(crate) struct ConfirmedTables {
    tables: DetachedTables,
    authority: AllocatorReleaseAuthority,
}

impl ConfirmedTables {
    fn new(tables: DetachedTables) -> Self {
        Self {
            tables,
            authority: AllocatorReleaseAuthority::confirmed(),
        }
    }

    /// Return every confirmed frame to the physical allocator in bounded batches.
    pub(crate) fn release(self) -> usize {
        let Self { tables, authority } = self;
        paging::release_page_table_frames(&authority, tables.as_slice())
    }
}

/// Resolution of one pending table retirement.
pub(crate) enum TableDisposition {
    /// The validated completion authorized release; the frames are owned by this value.
    Release(ConfirmedTables),
    /// Completion failed while matching the request; the frames must be quarantined.
    Quarantine(DetachedTables),
}

/// Binding of one detached-table removal to the completion that may resolve it.
///
/// Every live detached collection moves into this owner before the shootdown starts. The owner
/// captures root identity, incarnation, operation identity, range/whole-root scope and a
/// completion-sequence watermark. It resolves exactly once; dropping it unresolved quarantines
/// the frames and records the abandonment.
pub(crate) struct PendingTableRetirement {
    state: RetirementState,
    tables: DetachedTables,
}

impl PendingTableRetirement {
    /// Bind a detached collection to its root incarnation and removed scope.
    pub(crate) fn new(
        root: u64,
        incarnation: RootIncarnation,
        scope: RetirementScope,
        tables: DetachedTables,
    ) -> Self {
        let request = RetirementRequest::new(
            RootIdentity::new(root, incarnation.raw()),
            scope,
            next_retirement_operation(),
            current_completion_sequence(),
        );
        let nonempty = !tables.is_empty();
        Self {
            state: RetirementState::new(request, nonempty),
            tables,
        }
    }

    /// The exact request the architectural flush must cover.
    pub(crate) fn request(&self) -> RetirementRequest {
        self.state.request()
    }

    /// Resolve with an architectural completion receipt.
    ///
    /// Mismatched receipts return an error and leave the retirement pending (its eventual drop
    /// quarantines the frames). A matching receipt resolves once to release or quarantine.
    pub(crate) fn complete(
        &mut self,
        completion: TlbCompletion,
    ) -> Result<TableDisposition, CompletionError> {
        let disposition = self.state.complete(completion)?;
        let tables = core::mem::replace(&mut self.tables, DetachedTables::new());
        match disposition {
            FrameDisposition::Release => {
                Ok(TableDisposition::Release(ConfirmedTables::new(tables)))
            }
            FrameDisposition::Quarantine => Ok(TableDisposition::Quarantine(tables)),
        }
    }

    /// Explicitly resolve the pending retirement into quarantine ownership.
    pub(crate) fn quarantine(&mut self) -> DetachedTables {
        let _ = self.state.abandon();
        core::mem::replace(&mut self.tables, DetachedTables::new())
    }
}

impl Drop for PendingTableRetirement {
    fn drop(&mut self) {
        if !self.state.is_resolved() {
            let _ = self.state.abandon();
            ABANDONED_TABLE_RETIREMENTS.fetch_add(1, Ordering::AcqRel);
            let tables = core::mem::replace(&mut self.tables, DetachedTables::new());
            quarantine_tables(tables);
        }
    }
}

/// Validated authority to release one quiesced root's entire detached tree.
///
/// Minting re-validates the registered root incarnation, inactive lifecycle proof and
/// whole-root retirement request under the root lifetime interlock. The binding keeps root
/// identity and incarnation distinct from range-completion authority.
pub(crate) struct RootReleasePermit {
    _identity: RootIdentity,
    authority: AllocatorReleaseAuthority,
}

impl RootReleasePermit {
    /// Mint after the caller has established root inactivity and completed architectural
    /// retirement. Returns `None` if any quiescence precondition no longer holds.
    pub(crate) fn after_quiet_retirement(
        root: PhysAddr,
        incarnation: RootIncarnation,
    ) -> Option<Self> {
        let aligned = root.0 & !(crate::memory::frame::PAGE_SIZE - 1);
        if aligned == 0
            || ROOT_LIFECYCLE
                .registered_root(incarnation)
                .map(|value| value & !(crate::memory::frame::PAGE_SIZE - 1))
                != Some(aligned)
            || !ROOT_LIFECYCLE.root_inactive(incarnation)
        {
            return None;
        }
        let identity = RootIdentity::new(aligned, incarnation.raw());
        if !ROOT_LIFECYCLE.ever_published(incarnation) {
            // Exclusive construction ownership: a root that was never admitted for hardware
            // activation has never had a cached translation. This is a distinct authority from
            // a range or whole-root completion; it cannot release a published root's tables.
            return Some(Self {
                _identity: identity,
                authority: AllocatorReleaseAuthority::never_published(),
            });
        }
        let request = RetirementRequest::new(
            identity,
            RetirementScope::WholeRoot,
            next_retirement_operation(),
            current_completion_sequence(),
        );
        let mut state = RetirementState::new(request, true);
        match state.complete(TlbCompletion::from_whole_root_retirement(request)) {
            Ok(FrameDisposition::Release) => Some(Self {
                _identity: identity,
                authority: AllocatorReleaseAuthority::whole_root(),
            }),
            _ => None,
        }
    }

    /// Release a bounded batch of frames belonging to this quiesced root.
    pub(crate) fn release_frames(&self, frames: &[PhysAddr]) -> usize {
        paging::release_page_table_frames(&self.authority, frames)
    }
}
