// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Global physical frame allocator: the `raven-frames` buddy over the validated memory map.
//!
//! The buddy (A5a) manages the power-of-two range starting at the lowest usable frame; every
//! non-usable range from the boot map (kernel, loader, MMIO, ACPI, firmware) and every hole is
//! reserved. The per-CPU frame magazines (A5b) sit in front of it, indexed by the S75 CPU id, with
//! `frames_percpu=off` disabling them for debugging. The heap (`raven-kmem`) is independent and
//! never uses this path.
//!
//! Descriptor, hold-counter and buddy header storage is planned from the validated memory map and
//! reserved from physically accessible RAM during early bootstrap. Discontiguous memory is managed
//! as a sorted collection of independently sized buddy instances; there is no global frame cap.

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::kprintln;
use crate::sync::IrqSpinLock;
use raven_bootinfo::{MemoryKind, MemoryRegion};
use raven_rmm::PhysAddr as PagePhysAddr;

#[path = "frame_bootstrap.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod bootstrap;
#[path = "../../../crates/raven-frames/src/buddy.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod buddy;
#[path = "../../../crates/raven-frames/src/cache.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod cache;
#[path = "../../../crates/raven-frames/src/hold.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod hold;
#[path = "../../../crates/raven-frames/src/plan.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod plan;
#[path = "../../../crates/raven-frames/src/pool.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod pool;

use buddy::{BuddyAllocator, FrameState, NoPager};
use cache::FrameCache;
#[cfg(test)]
use hold::HoldSegment;
use hold::{
    HoldTable, TABLE_ADMITTED, TABLE_CONSTRUCTION, TABLE_DETACHED, TABLE_LIVE, TABLE_NORMAL,
    TABLE_QUARANTINED, TABLE_RELEASING,
};
use pool::FramePool;

/// Per-CPU magazine statistics.
pub use cache::CpuFrameStats;
pub use hold::PinBatch;
#[cfg(test)]
pub use hold::{PIN_COUNT_MASK, PIN_PENDING_FREE};
pub use plan::PAGE_SIZE;

/// Number of buddy orders; the top order is `ORDERS - 1`.
const ORDERS: usize = 18;
/// Physical direct-map capacity shared by the supported architectures.
pub const DIRECT_MAP_PHYSICAL_LIMIT: u64 = 0x0000_4000_0000_0000;
/// Per-CPU magazines: one cache per possible CPU.
const NCPUS: usize = crate::sched::smp::MAX_CPUS;
/// Frames each CPU's cache holds.
const CACHE_CAP: usize = 64;
/// Frames in each CPU's remote-free queue.
const REMOTE_CAP: usize = 32;
/// Refill when a cache drops below this many frames.
const LOW_WATERMARK: usize = 16;
/// Drain when a cache grows above this many frames.
const HIGH_WATERMARK: usize = 48;
/// Frames pulled from the buddy per refill.
const REFILL_BATCH: usize = 32;
/// Frames pushed to the buddy per drain.
pub(crate) const DRAIN_BATCH: usize = 32;
static RECLAIM: AtomicBool = AtomicBool::new(false);

/// Refills signal pressure, but may be under VM, heap or scheduler locks.
/// Only perform a scan on a shallow stack with the allocation locks gone.
#[inline]
pub(crate) fn reclaim_requested() -> bool {
    RECLAIM.load(Ordering::Relaxed)
}

pub(crate) fn request_reclaim() {
    RECLAIM.store(true, Ordering::Release);
}

pub(crate) fn reclaim_target() -> Option<(u64, u64)> {
    if !RECLAIM.swap(false, Ordering::AcqRel) {
        return None;
    }
    let snapshot = stats();
    let available = snapshot.total_bytes.saturating_sub(snapshot.reserved_bytes) / PAGE_SIZE;
    let (_, target) =
        raven_pager::residency::watermarks(available, crate::sched::smp::online_cpus());
    let free = snapshot.free_bytes / PAGE_SIZE;
    (free < target).then_some((free, target))
}
/// Frames in one CPU's local allocation magazine.
const LOCAL_CAP: usize = 16;

/// A per-CPU allocation magazine that a hit serves without the global allocator lock.
struct LocalCache {
    frames: [u64; LOCAL_CAP],
    len: usize,
    hits: u64,
    misses: u64,
    refills: u64,
}

/// Speculative fills may not consume the allocator's low-water reserve.
pub(crate) fn can_read_ahead() -> bool {
    if reclaim_requested() {
        return false;
    }
    ALLOCATOR.lock().as_ref().is_some_and(|state| {
        state.pool.free_frames()
            > state
                .free_minimum()
                .saturating_add(u64::from(raven_pager::managed::MAX_FILL_PAGES))
    })
}

impl LocalCache {
    const fn new() -> Self {
        Self {
            frames: [0; LOCAL_CAP],
            len: 0,
            hits: 0,
            misses: 0,
            refills: 0,
        }
    }

    fn push(&mut self, cpu: usize, frame: u64) -> bool {
        if self.len == LOCAL_CAP {
            return false;
        }
        let Some(slot) = self.frames.get_mut(self.len) else {
            return false;
        };
        let was_empty = self.len == 0;
        *slot = frame;
        self.len = self.len.saturating_add(1);
        if was_empty {
            mark_local_nonempty(cpu);
        }
        true
    }

    fn pop(&mut self, cpu: usize) -> Option<u64> {
        if self.len == 0 {
            return None;
        }
        self.len = self.len.saturating_sub(1);
        let frame = self.frames.get(self.len).copied();
        if self.len == 0 {
            clear_local_nonempty(cpu);
        }
        frame
    }

    fn contains(&self, frame: u64) -> bool {
        self.frames
            .get(..self.len)
            .is_some_and(|frames| frames.contains(&frame))
    }
}

/// Bitmask of magazines that currently hold at least one frame. Pushes require the allocator
/// lock, so a snapshot taken while holding it cannot miss a magazine that becomes nonempty.
static LOCAL_NONEMPTY: AtomicU64 = AtomicU64::new(0);

fn local_bit(cpu: usize) -> Option<u64> {
    1u64.checked_shl(u32::try_from(cpu).ok()?)
}

fn mark_local_nonempty(cpu: usize) {
    if let Some(bit) = local_bit(cpu) {
        LOCAL_NONEMPTY.fetch_or(bit, Ordering::Release);
    }
}

fn clear_local_nonempty(cpu: usize) {
    if let Some(bit) = local_bit(cpu) {
        LOCAL_NONEMPTY.fetch_and(!bit, Ordering::Release);
    }
}

/// True when any local magazine currently holds `frame`. Callers hold the allocator lock, so no
/// concurrent refill can move a frame into a magazine during the scan.
fn contains_local(frame: u64) -> bool {
    let mut mask = LOCAL_NONEMPTY.load(Ordering::Acquire);
    while mask != 0 {
        let cpu = usize::try_from(mask.trailing_zeros()).unwrap_or(NCPUS);
        let bit = mask & mask.wrapping_neg();
        mask &= !bit;
        if let Some(magazine) = LOCAL.get(cpu)
            && magazine.lock().contains(frame)
        {
            return true;
        }
    }
    false
}

/// Local magazines, one per possible CPU. The allocator lock is taken only by a refill.
static LOCAL: [IrqSpinLock<LocalCache>; NCPUS] =
    [const { IrqSpinLock::new(LocalCache::new()) }; NCPUS];

type Buddy<'a> = BuddyAllocator<'a, ORDERS, NoPager>;
type Cache = FrameCache<NCPUS, CACHE_CAP, REMOTE_CAP>;

/// Physical range mapped by the active direct map for early frame bootstrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectMap {
    /// First mapped physical byte.
    pub base: u64,
    /// One past the last mapped physical byte.
    pub end: u64,
}

impl DirectMap {
    /// Half-open physical direct-map range `[base, end)`.
    pub const fn new(base: u64, end: u64) -> Self {
        Self { base, end }
    }
}

/// A physical address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysAddr(pub u64);

/// Summary returned by [`stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Managed physical bytes.
    pub total_bytes: u64,
    /// Currently free physical bytes (buddy free plus per-CPU cached frames).
    pub free_bytes: u64,
    /// Physical bytes held in the per-CPU caches.
    pub cached_bytes: u64,
    /// Physical bytes reserved from the boot map.
    pub reserved_bytes: u64,
    /// Physical bytes currently handed out to callers.
    pub allocated_bytes: u64,
    /// Number of Usable regions in the map.
    pub regions: u64,
    /// Whether the per-CPU magazines are enabled.
    pub percpu: bool,
    /// Eligible physical bytes described by the boot map (usable and reclaimable RAM).
    pub eligible_bytes: u64,
    /// Eligible physical bytes inside the active direct-map window before metadata exclusion.
    pub accessible_bytes: u64,
    /// Physical bytes permanently reserved for allocator metadata.
    pub metadata_bytes: u64,
    /// Number of dynamically sized buddy instances.
    pub zones: u64,
    /// Highest managed physical frame, or `None` before initialisation.
    pub highest_managed_frame: Option<u64>,
}

/// Why the frame allocator could not be initialised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameInitError {
    /// The memory map is empty.
    EmptyMap,
    /// No Usable region above 1 MiB is large enough.
    NoUsableRegion,
    /// Sizes or addresses overflow.
    Overflow,
    /// The HHDM base is invalid.
    BadHhdm,
    /// The active direct-map window is invalid.
    BadDirectMap,
    /// The boot map has more runs than the validated map can hold.
    TooManyRegions,
    /// Accessible RAM cannot hold the required allocator metadata.
    NoMetadataSpace,
}

impl fmt::Display for FrameInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameInitError::EmptyMap => f.write_str("memory map is empty"),
            FrameInitError::NoUsableRegion => {
                f.write_str("no usable region for the frame allocator")
            }
            FrameInitError::Overflow => f.write_str("frame-allocator size overflow"),
            FrameInitError::BadHhdm => f.write_str("invalid HHDM base"),
            FrameInitError::BadDirectMap => f.write_str("invalid active direct-map window"),
            FrameInitError::TooManyRegions => f.write_str("too many frame-memory runs"),
            FrameInitError::NoMetadataSpace => {
                f.write_str("insufficient RAM for allocator metadata")
            }
        }
    }
}

/// Why a frame could not be freed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeError {
    /// The frame is outside the allocator's base/count range.
    OutOfRange,
    /// The frame was already free.
    DoubleFree,
    /// The frame is owned by a page-table tree or detached retirement collection.
    TableOwned,
    /// Deterministic selftest refusal of a known-allocated frame before allocator commit.
    FaultInjection,
    /// The allocator committed the free but the frame hold state could not be normalized.
    ReleasedUnnormalized,
}

/// Maximum frames processed by one bounded table-release batch.
pub(crate) const TABLE_RELEASE_BATCH: usize = 32;
/// Maximum frames processed by one ordinary-frame free batch.
pub const FREE_BATCH_CAPACITY: usize = 64;

/// Per-frame reason an allocator return was refused.
///
/// A refusal does not by itself prove that the physical frame remains exclusively allocated:
/// the frame may be invalid or already free. Callers retain only identities in the `Retained`
/// class as quarantined physical ownership and record the other dispositions explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameRejectionKind {
    /// A known allocated frame remains exclusively retained.
    Retained,
    /// A known allocated frame was refused by deterministic synthetic fault injection.
    RetainedInjected,
    /// The release authority did not observe a detached table frame for this identity.
    NotDetached,
    /// The allocator refused the frame as invalid, out of range, already free or table-owned.
    NotAllocated(FreeError),
    /// The allocator committed the free but the table state could not be normalized.
    ReleasedUnnormalized,
    /// An ordinary free batch refused a frame still owned by a table.
    TableOwned,
    /// A repeated identity in one input batch was not reconsidered.
    Duplicate,
}

impl FrameRejectionKind {
    /// True only when this disposition proves retained exclusive ownership.
    pub const fn is_retained(self) -> bool {
        matches!(self, Self::Retained | Self::RetainedInjected)
    }
}

/// Bounded inline rejection storage for one table-release batch.
///
/// No heap allocation is needed to retain rejected frame identities and dispositions; the caller
/// quarantines the retained identities after the frame locks are released.
pub struct RejectedTableBatch {
    frames: [PhysAddr; TABLE_RELEASE_BATCH],
    kinds: [FrameRejectionKind; TABLE_RELEASE_BATCH],
    len: usize,
}

impl RejectedTableBatch {
    pub(crate) const fn new() -> Self {
        Self {
            frames: [PhysAddr(0); TABLE_RELEASE_BATCH],
            kinds: [FrameRejectionKind::NotDetached; TABLE_RELEASE_BATCH],
            len: 0,
        }
    }

    pub(crate) fn push(&mut self, frame: PhysAddr, kind: FrameRejectionKind) -> bool {
        if self.len >= TABLE_RELEASE_BATCH {
            return false;
        }
        let Some(slot) = self.frames.get_mut(self.len) else {
            return false;
        };
        let Some(kind_slot) = self.kinds.get_mut(self.len) else {
            return false;
        };
        *slot = frame;
        *kind_slot = kind;
        self.len = self.len.saturating_add(1);
        true
    }

    /// Number of rejected identities retained in this batch.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// True when the batch rejected no frames.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Rejected frame identities in release order.
    pub fn as_slice(&self) -> &[PhysAddr] {
        self.frames.get(..self.len).unwrap_or(&[])
    }

    /// Exact per-frame disposition at `index`.
    pub fn kind(&self, index: usize) -> Option<FrameRejectionKind> {
        (index < self.len)
            .then(|| self.kinds.get(index).copied())
            .flatten()
    }

    /// Number of rejected identities proven still exclusively retained.
    pub fn retained_len(&self) -> usize {
        self.kinds
            .iter()
            .take(self.len)
            .filter(|kind| kind.is_retained())
            .count()
    }

    /// Number of rejected identities not retained by this release authority.
    pub fn not_retained_len(&self) -> usize {
        self.len.saturating_sub(self.retained_len())
    }
}

impl Default for RejectedTableBatch {
    fn default() -> Self {
        Self::new()
    }
}

/// Bounded inline rejection storage for one ordinary-frame free batch.
pub struct RejectedFrameBatch {
    frames: [PhysAddr; FREE_BATCH_CAPACITY],
    kinds: [FrameRejectionKind; FREE_BATCH_CAPACITY],
    len: usize,
}

impl RejectedFrameBatch {
    pub(crate) const fn new() -> Self {
        Self {
            frames: [PhysAddr(0); FREE_BATCH_CAPACITY],
            kinds: [FrameRejectionKind::NotDetached; FREE_BATCH_CAPACITY],
            len: 0,
        }
    }

    pub(crate) fn push(&mut self, frame: PhysAddr, kind: FrameRejectionKind) -> bool {
        if self.len >= FREE_BATCH_CAPACITY {
            return false;
        }
        let Some(slot) = self.frames.get_mut(self.len) else {
            return false;
        };
        let Some(kind_slot) = self.kinds.get_mut(self.len) else {
            return false;
        };
        *slot = frame;
        *kind_slot = kind;
        self.len = self.len.saturating_add(1);
        true
    }

    /// Number of rejected identities captured in this batch.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// True when no frame was rejected.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Rejected frame identities in input order.
    pub fn as_slice(&self) -> &[PhysAddr] {
        self.frames.get(..self.len).unwrap_or(&[])
    }

    /// Exact per-frame disposition at `index`.
    pub fn kind(&self, index: usize) -> Option<FrameRejectionKind> {
        (index < self.len)
            .then(|| self.kinds.get(index).copied())
            .flatten()
    }

    /// Number of rejected identities proven still exclusively retained.
    pub fn retained_len(&self) -> usize {
        self.kinds
            .iter()
            .take(self.len)
            .filter(|kind| kind.is_retained())
            .count()
    }

    /// Number of rejected identities not retained by this free call.
    pub fn not_retained_len(&self) -> usize {
        self.len.saturating_sub(self.retained_len())
    }
}

impl Default for RejectedFrameBatch {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of one bounded ordinary-frame batch return.
#[derive(Default)]
pub struct FreeBatchResult {
    /// Frames accepted and returned to the allocator.
    pub freed: usize,
    /// Rejected identities and their exact per-frame dispositions.
    pub rejected: RejectedFrameBatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableTokenPhase {
    Invalid,
    Construction,
    Admitted,
    Detached,
}

/// Opaque construction/detachment ownership proof for one page-table frame.
///
/// Fields are private to this module. Tokens are consumed by value and are never `Copy`/`Clone`;
/// the default value is invalid and rejected by every transition.
#[derive(Debug, PartialEq, Eq)]
pub struct TableToken {
    frame: PhysAddr,
    phase: TableTokenPhase,
}

impl Default for TableToken {
    fn default() -> Self {
        Self {
            frame: PhysAddr(0),
            phase: TableTokenPhase::Invalid,
        }
    }
}

struct State {
    pool: FramePool<'static, ORDERS>,
    cache: Cache,
    percpu: bool,
    usable_regions: u64,
    eligible_bytes: u64,
    accessible_bytes: u64,
    metadata_bytes: u64,
}

static ALLOCATOR: IrqSpinLock<Option<State>> = IrqSpinLock::new(None);
static HHDM_OFFSET: AtomicU64 = AtomicU64::new(0);
static PERCPU_ENABLED: AtomicBool = AtomicBool::new(true);

/// Identity shared by all events in one retirement operation. `subject` is the representative
/// frame for range-wide events; frame-specific events always carry their exact physical address.
/// This is telemetry only, not a release capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetirementTraceContext {
    pub root: u64,
    pub incarnation: u64,
    pub operation: u64,
    pub subject: u64,
}

pub const RETIREMENT_TRACE_RANGE_FRAME: u64 = u64::MAX;
pub const RETIREMENT_TRACE_NO_TARGET: u64 = u64::MAX;

impl Default for RetirementTraceContext {
    fn default() -> Self {
        Self::new(0, 0, 0)
    }
}

impl RetirementTraceContext {
    pub const fn new(root: u64, incarnation: u64, operation: u64) -> Self {
        Self {
            root,
            incarnation,
            operation,
            subject: RETIREMENT_TRACE_RANGE_FRAME,
        }
    }

    pub const fn with_subject(mut self, subject: u64) -> Self {
        self.subject = subject;
        self
    }
}

const RETIREMENT_CONTEXT_DEPTH: usize = 8;

struct RetirementContextStack {
    depth: AtomicUsize,
    slots: core::cell::UnsafeCell<[RetirementTraceContext; RETIREMENT_CONTEXT_DEPTH]>,
}

impl RetirementContextStack {
    const fn new() -> Self {
        Self {
            depth: AtomicUsize::new(0),
            slots: core::cell::UnsafeCell::new(
                [RetirementTraceContext::new(0, 0, 0); RETIREMENT_CONTEXT_DEPTH],
            ),
        }
    }
}

// SAFETY: each CPU has one stack and guards are exited in LIFO order. Producers on that CPU are
// serialized by interrupt entry/exit, while the atomic depth publishes the active slot index.
unsafe impl Sync for RetirementContextStack {}

static RETIREMENT_CONTEXT_STACKS: [RetirementContextStack; crate::sched::smp::MAX_CPUS] =
    [const { RetirementContextStack::new() }; crate::sched::smp::MAX_CPUS];

/// A nested operation-context scope. It stores no state in the address space or process.
#[must_use]
pub(crate) struct RetirementTraceScope {
    cpu: usize,
    depth: usize,
    armed: bool,
}

impl Drop for RetirementTraceScope {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(stack) = RETIREMENT_CONTEXT_STACKS.get(self.cpu) else {
            return;
        };
        let previous = stack.depth.fetch_sub(1, Ordering::AcqRel);
        debug_assert_eq!(previous, self.depth.saturating_add(1));
    }
}

pub(crate) fn enter_retirement_trace_context(
    context: RetirementTraceContext,
) -> RetirementTraceScope {
    let cpu = crate::sched::smp::percpu::this_cpu();
    if !RETIREMENT_TRACE_ENABLED.load(Ordering::Acquire) {
        return RetirementTraceScope {
            cpu,
            depth: 0,
            armed: false,
        };
    }
    let Some(stack) = RETIREMENT_CONTEXT_STACKS.get(cpu) else {
        return RetirementTraceScope {
            cpu,
            depth: 0,
            armed: false,
        };
    };
    let depth = stack.depth.fetch_add(1, Ordering::AcqRel);
    if depth >= RETIREMENT_CONTEXT_DEPTH {
        stack.depth.fetch_sub(1, Ordering::AcqRel);
        RETIREMENT_TRACE_LOST.fetch_add(1, Ordering::AcqRel);
        return RetirementTraceScope {
            cpu,
            depth: 0,
            armed: false,
        };
    }
    // SAFETY: this CPU claimed the slot at `depth`; nested guards use higher indices and lower
    // indices remain unchanged until this guard drops.
    unsafe {
        if let Some(slot) = (*stack.slots.get()).get_mut(depth) {
            *slot = context;
        }
    }
    RetirementTraceScope {
        cpu,
        depth,
        armed: true,
    }
}

pub(crate) fn current_retirement_trace_context() -> RetirementTraceContext {
    if !RETIREMENT_TRACE_ENABLED.load(Ordering::Acquire) {
        return RetirementTraceContext::default();
    }
    let cpu = crate::sched::smp::percpu::this_cpu();
    let Some(stack) = RETIREMENT_CONTEXT_STACKS.get(cpu) else {
        return RetirementTraceContext::default();
    };
    let depth = stack.depth.load(Ordering::Acquire);
    if depth == 0 {
        return RetirementTraceContext::default();
    }
    // SAFETY: the acquire load observes a published active slot. The owning guard cannot exit
    // on this CPU until the current operation or interrupt handler returns.
    unsafe {
        (*stack.slots.get())
            .get(depth.saturating_sub(1))
            .copied()
            .unwrap_or_default()
    }
}

/// Interrupt-mailbox representation of an operation context and its request sequence. A generation
/// counter makes replacement detectable without blocking an interrupt handler. Shooters serialize
/// writers through their active shootdown guard; readers make only a bounded number of attempts.
pub(crate) struct RetirementTraceMailbox {
    generation: AtomicU64,
    sequence: AtomicU64,
    root: AtomicU64,
    incarnation: AtomicU64,
    operation: AtomicU64,
    subject: AtomicU64,
}

impl RetirementTraceMailbox {
    pub(crate) const fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            sequence: AtomicU64::new(0),
            root: AtomicU64::new(0),
            incarnation: AtomicU64::new(0),
            operation: AtomicU64::new(0),
            subject: AtomicU64::new(RETIREMENT_TRACE_RANGE_FRAME),
        }
    }

    pub(crate) fn store(&self, context: RetirementTraceContext, sequence: u64) {
        // Odd generations denote an in-progress replacement; the second increment publishes all
        // fields and the request tag together. SeqCst RMWs also order the pending publication.
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.sequence.store(sequence, Ordering::SeqCst);
        self.root.store(context.root, Ordering::SeqCst);
        self.incarnation
            .store(context.incarnation, Ordering::SeqCst);
        self.operation.store(context.operation, Ordering::SeqCst);
        self.subject.store(context.subject, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Read a coherent context only when it belongs to `sequence`. Replacement or an unstable
    /// generation returns `None` after four immediate attempts; an NMI never waits for a writer.
    pub(crate) fn load(&self, sequence: u64) -> Option<RetirementTraceContext> {
        for _ in 0..4 {
            let generation = self.generation.load(Ordering::SeqCst);
            if generation & 1 != 0 {
                continue;
            }
            let recorded_sequence = self.sequence.load(Ordering::SeqCst);
            let context = RetirementTraceContext {
                root: self.root.load(Ordering::SeqCst),
                incarnation: self.incarnation.load(Ordering::SeqCst),
                operation: self.operation.load(Ordering::SeqCst),
                subject: self.subject.load(Ordering::SeqCst),
            };
            if self.generation.load(Ordering::SeqCst) != generation {
                continue;
            }
            if recorded_sequence != sequence {
                return None;
            }
            return Some(context);
        }
        None
    }
}

/// Events required to prove retirement ordering for an identifiable frame and operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetirementEventKind {
    Unknown,
    ParentUnlink,
    RemovalPublished,
    TargetSnapshot,
    Invalidation,
    /// The shooter's accepted observation; `cpu` is the observer and `target` the responder.
    Acknowledgement,
    ReaderDeparture,
    AllocatorRelease,
    Allocation,
    RootRetired,
}

/// One immutable event in the bounded retirement trace. Sequence numbers are assigned by one
/// atomic producer counter and are the ordering key used by the cold regression decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetirementEvent {
    pub sequence: u64,
    pub root: u64,
    pub incarnation: u64,
    pub operation: u64,
    pub frame: u64,
    pub cpu: u64,
    /// Target CPU for target-correlated events, or RETIREMENT_TRACE_NO_TARGET.
    pub target: u64,
    pub kind: RetirementEventKind,
    pub detail: u64,
    /// Sequence of the release linked to a subsequent allocation, when known.
    pub related: u64,
}

impl Default for RetirementEvent {
    fn default() -> Self {
        Self {
            sequence: 0,
            root: 0,
            incarnation: 0,
            operation: 0,
            frame: 0,
            cpu: 0,
            target: RETIREMENT_TRACE_NO_TARGET,
            kind: RetirementEventKind::Unknown,
            detail: 0,
            related: 0,
        }
    }
}

pub const RETIREMENT_TRACE_CAPACITY: usize = 1024;
const RETIREMENT_TRACE_WRITING: u64 = u64::MAX;

struct RetirementEventSlot {
    state: AtomicU64,
    event: core::cell::UnsafeCell<RetirementEvent>,
}

impl RetirementEventSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU64::new(0),
            event: core::cell::UnsafeCell::new(RetirementEvent {
                sequence: 0,
                root: 0,
                incarnation: 0,
                operation: 0,
                frame: 0,
                cpu: 0,
                target: RETIREMENT_TRACE_NO_TARGET,
                kind: RetirementEventKind::Unknown,
                detail: 0,
                related: 0,
            }),
        }
    }
}

// SAFETY: each slot is claimed with an atomic zero -> WRITING transition before its event is
// written, and published with a release store afterwards. Readers acquire the state before
// copying and only clear the exact sequence they observed. Producers never access another
// slot's event without first claiming it.
unsafe impl Sync for RetirementEventSlot {}

static RETIREMENT_TRACE_SLOTS: [RetirementEventSlot; RETIREMENT_TRACE_CAPACITY] =
    [const { RetirementEventSlot::new() }; RETIREMENT_TRACE_CAPACITY];
static RETIREMENT_TRACE_NEXT: AtomicU64 = AtomicU64::new(1);
static RETIREMENT_TRACE_ENABLED: AtomicBool = AtomicBool::new(false);
static RETIREMENT_TRACE_LOST: AtomicU64 = AtomicU64::new(0);
static RETIREMENT_TRACE_ACTIVE: AtomicU64 = AtomicU64::new(0);
static RETIREMENT_TRACE_READ_LOCK: IrqSpinLock<()> = IrqSpinLock::new(());

struct RetirementTraceProducer;

impl Drop for RetirementTraceProducer {
    fn drop(&mut self) {
        RETIREMENT_TRACE_ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

fn wait_for_retirement_producers() {
    while RETIREMENT_TRACE_ACTIVE.load(Ordering::Acquire) != 0 {
        core::hint::spin_loop();
    }
}

/// Record one event without allocating, formatting, or taking a producer lock. If every slot is
/// occupied, the event is counted as lost rather than silently disappearing.
pub(crate) fn record_retirement_event(
    context: RetirementTraceContext,
    frame: PhysAddr,
    kind: RetirementEventKind,
    detail: u64,
) {
    record_retirement_target_event(context, frame, kind, detail, RETIREMENT_TRACE_NO_TARGET);
}

/// Record an event correlated with a target CPU. Target snapshots and their responses carry the
/// mailbox sequence in `detail`; the shooter's local invalidation uses the no-target form above.
pub(crate) fn record_retirement_target_event(
    context: RetirementTraceContext,
    frame: PhysAddr,
    kind: RetirementEventKind,
    detail: u64,
    target: u64,
) {
    if !RETIREMENT_TRACE_ENABLED.load(Ordering::Acquire) {
        return;
    }
    RETIREMENT_TRACE_ACTIVE.fetch_add(1, Ordering::AcqRel);
    let _producer = RetirementTraceProducer;
    if !RETIREMENT_TRACE_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let sequence = RETIREMENT_TRACE_NEXT.fetch_add(1, Ordering::AcqRel);
    if sequence == 0 || sequence == RETIREMENT_TRACE_WRITING {
        RETIREMENT_TRACE_LOST.fetch_add(1, Ordering::AcqRel);
        return;
    }
    let start = (sequence as usize) % RETIREMENT_TRACE_CAPACITY;
    for offset in 0..RETIREMENT_TRACE_CAPACITY {
        let index = start.saturating_add(offset) % RETIREMENT_TRACE_CAPACITY;
        let Some(slot) = RETIREMENT_TRACE_SLOTS.get(index) else {
            continue;
        };
        if slot
            .state
            .compare_exchange(
                0,
                RETIREMENT_TRACE_WRITING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            continue;
        }
        let event = RetirementEvent {
            sequence,
            root: context.root,
            incarnation: context.incarnation,
            operation: context.operation,
            frame: if frame.0 == RETIREMENT_TRACE_RANGE_FRAME {
                context.subject
            } else {
                frame.0
            },
            cpu: crate::sched::smp::percpu::this_cpu() as u64,
            target,
            kind,
            detail,
            related: 0,
        };
        // SAFETY: this slot was claimed by the compare_exchange above and remains in WRITING
        // until the release store below publishes the fully initialized event.
        unsafe {
            *slot.event.get() = event;
        }
        slot.state.store(sequence, Ordering::Release);
        return;
    }
    RETIREMENT_TRACE_LOST.fetch_add(1, Ordering::AcqRel);
}

fn record_allocation_event(frame: PhysAddr) {
    record_retirement_event(
        RetirementTraceContext::default(),
        frame,
        RetirementEventKind::Allocation,
        0,
    );
}

/// Arm a fresh trace. The caller must quiesce producers before resetting a previous trace.
pub(crate) fn arm_retirement_trace() {
    let _read = RETIREMENT_TRACE_READ_LOCK.lock();
    RETIREMENT_TRACE_ENABLED.store(false, Ordering::Release);
    wait_for_retirement_producers();
    for slot in &RETIREMENT_TRACE_SLOTS {
        slot.state.store(0, Ordering::Release);
    }
    RETIREMENT_TRACE_NEXT.store(1, Ordering::Release);
    RETIREMENT_TRACE_LOST.store(0, Ordering::Release);
    RETIREMENT_TRACE_ENABLED.store(true, Ordering::Release);
}

pub(crate) fn disarm_retirement_trace() {
    RETIREMENT_TRACE_ENABLED.store(false, Ordering::Release);
}

pub(crate) fn retirement_trace_enabled() -> bool {
    RETIREMENT_TRACE_ENABLED.load(Ordering::Acquire)
}

pub(crate) fn retirement_trace_lost() -> u64 {
    RETIREMENT_TRACE_LOST.load(Ordering::Acquire)
}

/// One-shot live regression gate immediately after a target publishes shootdown completion.
/// The handler remains outside the trace producer section while paused, so the shooter can drain
/// the evidence that was visible when completion became observable.
static TEST_ACK_SIGNAL_PAUSE_ARMED: AtomicBool = AtomicBool::new(false);
static TEST_ACK_SIGNAL_PAUSE_CPU: AtomicU64 = AtomicU64::new(0);
static TEST_ACK_SIGNAL_PAUSE_REACHED: AtomicBool = AtomicBool::new(false);
static TEST_ACK_SIGNAL_PAUSE_RESUME: AtomicBool = AtomicBool::new(false);

pub(crate) fn test_arm_ack_signal_pause(cpu: usize) {
    TEST_ACK_SIGNAL_PAUSE_CPU.store(cpu as u64, Ordering::Release);
    TEST_ACK_SIGNAL_PAUSE_REACHED.store(false, Ordering::Release);
    TEST_ACK_SIGNAL_PAUSE_RESUME.store(false, Ordering::Release);
    TEST_ACK_SIGNAL_PAUSE_ARMED.store(true, Ordering::Release);
}

pub(crate) fn test_ack_signal_pause_point() {
    if !RETIREMENT_TRACE_ENABLED.load(Ordering::Acquire)
        || !TEST_ACK_SIGNAL_PAUSE_ARMED.load(Ordering::Acquire)
        || crate::sched::smp::percpu::this_cpu() as u64
            != TEST_ACK_SIGNAL_PAUSE_CPU.load(Ordering::Acquire)
    {
        return;
    }
    if TEST_ACK_SIGNAL_PAUSE_ARMED.swap(false, Ordering::AcqRel) {
        TEST_ACK_SIGNAL_PAUSE_REACHED.store(true, Ordering::Release);
        while !TEST_ACK_SIGNAL_PAUSE_RESUME.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
    }
}

pub(crate) fn test_ack_signal_pause_reached() -> bool {
    TEST_ACK_SIGNAL_PAUSE_REACHED.load(Ordering::Acquire)
}

pub(crate) fn test_resume_ack_signal() {
    TEST_ACK_SIGNAL_PAUSE_RESUME.store(true, Ordering::Release);
    TEST_ACK_SIGNAL_PAUSE_ARMED.store(false, Ordering::Release);
}

/// Drain and decode events on the cold test path. Allocation events are linked to the latest
/// preceding release of the same physical frame, preserving its retirement operation identity.
/// The returned count includes records lost to capacity or an incomplete concurrent slot.
pub(crate) fn take_retirement_events(out: &mut alloc::vec::Vec<RetirementEvent>) -> u64 {
    let _read = RETIREMENT_TRACE_READ_LOCK.lock();
    disarm_retirement_trace();
    wait_for_retirement_producers();
    out.clear();
    for slot in &RETIREMENT_TRACE_SLOTS {
        let sequence = slot.state.load(Ordering::Acquire);
        if sequence == 0 {
            continue;
        }
        if sequence == RETIREMENT_TRACE_WRITING {
            RETIREMENT_TRACE_LOST.fetch_add(1, Ordering::AcqRel);
            continue;
        }
        // SAFETY: the acquire load observed a published sequence. This consumer holds the read
        // lock and clears the exact sequence after copying, so no producer can reuse the slot
        // between the copy and the compare_exchange.
        let event = unsafe { *slot.event.get() };
        if slot
            .state
            .compare_exchange(sequence, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            out.push(event);
        } else {
            RETIREMENT_TRACE_LOST.fetch_add(1, Ordering::AcqRel);
        }
    }
    out.sort_unstable_by_key(|event| event.sequence);
    for index in 0..out.len() {
        let Some(event) = out.get(index).copied() else {
            continue;
        };
        if event.kind != RetirementEventKind::Allocation || event.operation != 0 {
            continue;
        }
        let mut linked = None;
        for prior in (0..index).rev() {
            let Some(candidate) = out.get(prior).copied() else {
                continue;
            };
            if candidate.kind == RetirementEventKind::AllocatorRelease
                && candidate.frame == event.frame
            {
                linked = Some(candidate);
                break;
            }
        }
        if let Some(release) = linked
            && let Some(event) = out.get_mut(index)
        {
            event.root = release.root;
            event.incarnation = release.incarnation;
            event.operation = release.operation;
            event.related = release.sequence;
        }
    }
    retirement_trace_lost()
}

fn retirement_trace_later(slot: &mut Option<u64>, sequence: u64) {
    *slot = Some(slot.map_or(sequence, |previous| previous.max(sequence)));
}

/// Validate the event ordering for one physical frame in one retirement operation. Range-wide
/// shootdown events carry the operation identity; release and reuse events carry the exact frame.
pub(crate) fn validate_retirement_operation(
    events: &[RetirementEvent],
    operation: u64,
    frame: u64,
) -> Result<(), &'static str> {
    if operation == 0 || frame == RETIREMENT_TRACE_RANGE_FRAME {
        return Err("missing operation or frame identity");
    }
    let mut release = None;
    for event in events {
        if event.operation == operation
            && event.frame == frame
            && event.kind == RetirementEventKind::AllocatorRelease
        {
            if release.is_some() {
                return Err("duplicate allocator release");
            }
            release = Some(*event);
        }
    }
    let release = release.ok_or("missing allocator release")?;
    if release.detail != 0 {
        return Err("release normalization failed");
    }
    if release.incarnation == 0 {
        return Err("missing root incarnation");
    }

    let mut publication = None;
    let mut reader = None;
    let mut unlink = None;
    let mut shooter = None;
    for event in events {
        if event.operation != operation {
            continue;
        }
        if event.root != release.root || event.incarnation != release.incarnation {
            return Err("root incarnation mismatch");
        }
        match event.kind {
            RetirementEventKind::RemovalPublished => {
                retirement_trace_later(&mut publication, event.sequence);
            }
            RetirementEventKind::ReaderDeparture => {
                retirement_trace_later(&mut reader, event.sequence);
            }
            RetirementEventKind::ParentUnlink if event.frame == frame => {
                retirement_trace_later(&mut unlink, event.sequence);
            }
            RetirementEventKind::TargetSnapshot => {
                if shooter.is_some_and(|cpu| cpu != event.cpu) {
                    return Err("conflicting shooter CPU");
                }
                shooter = Some(event.cpu);
            }
            _ => {}
        }
    }
    let publication = publication.ok_or("missing removal publication")?;
    let reader = reader.ok_or("missing software-reader departure")?;
    let unlink = unlink.ok_or("missing parent unlink")?;
    let shooter = shooter.ok_or("missing target snapshot")?;
    if unlink >= publication {
        return Err("unlink after publication");
    }
    if publication >= reader {
        return Err("reader departure precedes publication");
    }

    // The shooter's local invalidation has no target. Remote responses always carry their target
    // CPU, so a local event cannot satisfy a missing remote invalidation.
    let mut local_invalidation = None;
    for event in events {
        if event.operation == operation
            && event.kind == RetirementEventKind::Invalidation
            && event.target == RETIREMENT_TRACE_NO_TARGET
            && event.cpu == shooter
        {
            retirement_trace_later(&mut local_invalidation, event.sequence);
        }
    }
    let local_invalidation = local_invalidation.ok_or("missing shooter invalidation")?;
    if publication >= local_invalidation {
        return Err("shooter invalidation precedes publication");
    }

    for snapshot in events {
        if snapshot.operation != operation || snapshot.kind != RetirementEventKind::TargetSnapshot {
            continue;
        }
        if snapshot.target == RETIREMENT_TRACE_NO_TARGET {
            return Err("target snapshot missing CPU identity");
        }
        if snapshot.detail == 0 {
            return Err("target snapshot missing request sequence");
        }
        if snapshot.sequence <= publication {
            return Err("target snapshot precedes publication");
        }
        if snapshot.sequence <= local_invalidation {
            return Err("target snapshot precedes shooter invalidation");
        }

        let mut invalidation = None;
        let mut acknowledgement = None;
        for event in events {
            if event.operation != operation || event.target != snapshot.target {
                continue;
            }
            match event.kind {
                RetirementEventKind::TargetSnapshot => {
                    if event.detail != snapshot.detail {
                        return Err("conflicting target request sequences");
                    }
                }
                RetirementEventKind::Invalidation => {
                    if event.cpu != snapshot.target {
                        return Err("target invalidation CPU mismatch");
                    }
                    if event.detail != snapshot.detail {
                        return Err("mismatched target request sequence");
                    }
                    if event.sequence <= snapshot.sequence {
                        return Err("target invalidation precedes snapshot");
                    }
                    // Fixed and NMI deliveries can nest and record redundant matching flushes.
                    // The earliest one is the witness; every record must still match this target
                    // and request, and that witness must precede the shooter's acknowledgement.
                    invalidation = Some(
                        invalidation
                            .map_or(event.sequence, |previous: u64| previous.min(event.sequence)),
                    );
                }
                RetirementEventKind::Acknowledgement => {
                    if event.cpu != shooter {
                        return Err("acknowledgement observer CPU mismatch");
                    }
                    if event.detail != snapshot.detail {
                        return Err("mismatched target request sequence");
                    }
                    if event.sequence <= snapshot.sequence {
                        return Err("target acknowledgement precedes snapshot");
                    }
                    if acknowledgement.replace(event.sequence).is_some() {
                        return Err("duplicate target acknowledgement");
                    }
                }
                _ => {}
            }
        }
        let invalidation = invalidation.ok_or("missing target invalidation")?;
        let acknowledgement = acknowledgement.ok_or("missing target acknowledgement")?;
        if invalidation >= acknowledgement {
            return Err("target acknowledgement precedes invalidation");
        }
        if release.sequence <= acknowledgement {
            return Err("release before acknowledgement");
        }
    }
    if release.sequence <= local_invalidation {
        return Err("release before invalidation");
    }
    if release.sequence <= reader {
        return Err("release before software-reader departure");
    }

    let mut reused = false;
    for event in events {
        if event.kind == RetirementEventKind::Allocation
            && event.frame == frame
            && event.related == release.sequence
        {
            if event.operation != operation {
                return Err("allocation lost retirement operation identity");
            }
            if event.sequence <= release.sequence {
                return Err("allocation precedes release");
            }
            reused = true;
        }
    }
    if !reused {
        return Err("missing subsequent allocation");
    }
    Ok(())
}

/// Batched allocation calls, frames returned, and cycles spent waiting for and holding the
/// allocator lock. These measure the heap's bounded allocation batches, not every caller.
/// Deterministic selftest pause inside table release/construction-unwind critical sections.
static TEST_RELEASE_PAUSE_ARMED: AtomicBool = AtomicBool::new(false);
static TEST_RELEASE_PAUSE_REACHED: AtomicBool = AtomicBool::new(false);
static TEST_RELEASE_PAUSE_TARGET: AtomicU64 = AtomicU64::new(0);
static TEST_RELEASE_PAUSE_CURRENT: AtomicU64 = AtomicU64::new(0);
static TEST_RELEASE_CONTENTION_OBSERVED: AtomicBool = AtomicBool::new(false);
static TEST_RELEASE_CONTENTION_TIMEOUT: AtomicBool = AtomicBool::new(false);

pub(crate) fn test_arm_release_pause(frame: u64) {
    TEST_RELEASE_PAUSE_TARGET.store(frame, Ordering::Release);
    TEST_RELEASE_PAUSE_REACHED.store(false, Ordering::Release);
    TEST_RELEASE_CONTENTION_OBSERVED.store(false, Ordering::Release);
    TEST_RELEASE_CONTENTION_TIMEOUT.store(false, Ordering::Release);
    TEST_RELEASE_PAUSE_ARMED.store(true, Ordering::Release);
}

pub(crate) fn test_disarm_release_pause() {
    TEST_RELEASE_PAUSE_ARMED.store(false, Ordering::Release);
    TEST_RELEASE_PAUSE_REACHED.store(false, Ordering::Release);
    TEST_RELEASE_PAUSE_TARGET.store(0, Ordering::Release);
    TEST_RELEASE_PAUSE_CURRENT.store(0, Ordering::Release);
    TEST_RELEASE_CONTENTION_OBSERVED.store(false, Ordering::Release);
    TEST_RELEASE_CONTENTION_TIMEOUT.store(false, Ordering::Release);
}

pub(crate) fn test_release_contention_observed() -> bool {
    TEST_RELEASE_CONTENTION_OBSERVED.load(Ordering::Acquire)
}

pub(crate) fn test_release_contention_timed_out() -> bool {
    TEST_RELEASE_CONTENTION_TIMEOUT.load(Ordering::Acquire)
}

/// Observe that the paused operation currently holds the frame-ownership lock.
///
/// The competing CPU calls this before attempting its own acquisition; a successful `try_lock`
/// would mean the pause point is not actually serializing the operation.
pub(crate) fn test_observe_release_contention() -> bool {
    match FRAME_HOLDS.try_lock() {
        Some(guard) => {
            drop(guard);
            false
        }
        None => {
            TEST_RELEASE_CONTENTION_OBSERVED.store(true, Ordering::Release);
            true
        }
    }
}

/// Selftest-only deterministic table-release rejection count.
static TEST_REJECT_RELEASES: AtomicU64 = AtomicU64::new(0);
/// Selftest-only deterministic construction-unwind rejection count.
static TEST_REJECT_UNLINKED_RELEASES: AtomicU64 = AtomicU64::new(0);
static TEST_RELEASE_ALLOCATOR_ERROR: AtomicU64 = AtomicU64::new(0);
static TEST_UNLINKED_ALLOCATOR_ERROR: AtomicU64 = AtomicU64::new(0);

const fn encode_free_error(error: FreeError) -> u64 {
    match error {
        FreeError::OutOfRange => 1,
        FreeError::DoubleFree => 2,
        FreeError::TableOwned => 3,
        FreeError::FaultInjection => 4,
        FreeError::ReleasedUnnormalized => 5,
    }
}

const fn decode_free_error(code: u64) -> Option<FreeError> {
    match code {
        1 => Some(FreeError::OutOfRange),
        2 => Some(FreeError::DoubleFree),
        3 => Some(FreeError::TableOwned),
        4 => Some(FreeError::FaultInjection),
        5 => Some(FreeError::ReleasedUnnormalized),
        _ => None,
    }
}

pub(crate) fn test_arm_release_rejection(count: u64) {
    TEST_REJECT_RELEASES.store(count, Ordering::Release);
}

pub(crate) fn test_disarm_release_rejection() {
    TEST_REJECT_RELEASES.store(0, Ordering::Release);
}

pub(crate) fn test_arm_unlinked_release_rejection(count: u64) {
    TEST_REJECT_UNLINKED_RELEASES.store(count, Ordering::Release);
}

pub(crate) fn test_disarm_unlinked_release_rejection() {
    TEST_REJECT_UNLINKED_RELEASES.store(0, Ordering::Release);
}

pub(crate) fn test_arm_release_allocator_rejection(error: FreeError) {
    TEST_RELEASE_ALLOCATOR_ERROR.store(encode_free_error(error), Ordering::Release);
}

pub(crate) fn test_disarm_release_allocator_rejection() {
    TEST_RELEASE_ALLOCATOR_ERROR.store(0, Ordering::Release);
}

pub(crate) fn test_arm_unlinked_allocator_rejection(error: FreeError) {
    TEST_UNLINKED_ALLOCATOR_ERROR.store(encode_free_error(error), Ordering::Release);
}

pub(crate) fn test_disarm_unlinked_allocator_rejection() {
    TEST_UNLINKED_ALLOCATOR_ERROR.store(0, Ordering::Release);
}

fn take_allocator_rejection(counter: &AtomicU64) -> Option<FreeError> {
    let code = counter.swap(0, Ordering::AcqRel);
    decode_free_error(code)
}

fn take_rejection(counter: &AtomicU64) -> bool {
    loop {
        let remaining = counter.load(Ordering::Acquire);
        if remaining == 0 {
            return false;
        }
        if counter
            .compare_exchange(
                remaining,
                remaining.saturating_sub(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return true;
        }
    }
}

fn test_release_rejected() -> bool {
    take_rejection(&TEST_REJECT_RELEASES)
}

fn test_unlinked_release_rejected() -> bool {
    take_rejection(&TEST_REJECT_UNLINKED_RELEASES)
}

pub(crate) fn test_release_pause_reached() -> bool {
    TEST_RELEASE_PAUSE_REACHED.load(Ordering::Acquire)
}

pub(crate) fn test_release_pause_current() -> u64 {
    TEST_RELEASE_PAUSE_CURRENT.load(Ordering::Acquire)
}

fn test_release_pause_point(frame: u64) {
    if !TEST_RELEASE_PAUSE_ARMED.load(Ordering::Acquire)
        || !TEST_RELEASE_PAUSE_ARMED.swap(false, Ordering::AcqRel)
    {
        return;
    }
    let target = TEST_RELEASE_PAUSE_TARGET.load(Ordering::Acquire);
    if target != 0 && target != frame {
        return;
    }
    TEST_RELEASE_PAUSE_CURRENT.store(frame, Ordering::Release);
    TEST_RELEASE_PAUSE_REACHED.store(true, Ordering::Release);
    let start = crate::time::now_ns();
    const CONTENTION_TIMEOUT_NS: u64 = 500_000_000;
    while !TEST_RELEASE_CONTENTION_OBSERVED.load(Ordering::Acquire) {
        if crate::time::now_ns().saturating_sub(start) >= CONTENTION_TIMEOUT_NS {
            TEST_RELEASE_CONTENTION_TIMEOUT.store(true, Ordering::Release);
            break;
        }
        core::hint::spin_loop();
    }
    TEST_RELEASE_PAUSE_REACHED.store(false, Ordering::Release);
}

static BATCH_CALLS: AtomicU64 = AtomicU64::new(0);
static BATCH_FRAMES: AtomicU64 = AtomicU64::new(0);
static BATCH_WAIT_CYCLES: AtomicU64 = AtomicU64::new(0);
static BATCH_HOLD_CYCLES: AtomicU64 = AtomicU64::new(0);

/// Frame-release path counters `(batches, frames, global_lock_acquisitions)`.
///
/// A single-frame release is a batch of one, so the S917 release test distinguishes the old
/// per-frame path from the batched capture path by the lock count.
static RELEASE_BATCHES: AtomicU64 = AtomicU64::new(0);
static RELEASE_FRAMES: AtomicU64 = AtomicU64::new(0);
static RELEASE_LOCKS: AtomicU64 = AtomicU64::new(0);

/// Frames served from a local magazine by the bounded batch allocator.
static BATCH_LOCAL_FRAMES: AtomicU64 = AtomicU64::new(0);
/// Times a contiguous allocation returned local magazine frames to the buddy.
static MAGAZINE_DRAINS: AtomicU64 = AtomicU64::new(0);
/// Frames returned to the buddy by those contiguous-allocation drains.
static MAGAZINE_DRAINED: AtomicU64 = AtomicU64::new(0);

/// Dynamic hold and copy-on-write counters, installed by [`init`].
static FRAME_HOLDS: IrqSpinLock<Option<HoldTable<'static>>> = IrqSpinLock::new(None);

/// Pin every frame in `frames` with one registry lock acquisition.
///
/// Returns `None` without taking any pin when a frame is outside the managed range or its pin
/// count would exceed [`PIN_COUNT_MASK`]. The caller then maps no capture and the frames stay
/// owned by their address space.
pub fn pin_frames(frames: &[PagePhysAddr]) -> Option<PinBatch> {
    let mut guard = FRAME_HOLDS.lock();
    let holds = guard.as_mut()?;
    let mut batch = PinBatch {
        locks: 1,
        ..PinBatch::default()
    };
    holds
        .pin(frames, |frame| frame.0, &mut batch)
        .then_some(batch)
}

/// Drop one pin per frame with one registry lock acquisition.
///
/// A frame whose mapping teardown already ran is freed after the lock is released, and only when
/// this batch dropped its last pin. Frames are freed outside the registry lock so the allocator
/// never runs under it. Consumes the identities: compact deferred frees into
/// the already visited prefix, so teardown needs no allocation even under OOM.
pub fn unpin_frames(frames: &mut [PagePhysAddr]) -> PinBatch {
    let mut batch = PinBatch {
        locks: 1,
        ..PinBatch::default()
    };
    let released = {
        let mut guard = FRAME_HOLDS.lock();
        guard
            .as_mut()
            .map_or(0, |holds| holds.unpin(frames, |frame| frame.0, &mut batch))
    };
    for frame in frames.iter().take(released) {
        if free_frame(PhysAddr(frame.0)).is_ok() {
            batch.freed = batch.freed.saturating_add(1);
        }
    }
    batch
}

/// Record that the frame's mapping is gone and defer the free to the last unpin.
///
/// Returns true when a capture still holds the frame; the caller must leave the frame allocated.
pub fn defer_pinned_free(physical: u64) -> bool {
    let mut guard = FRAME_HOLDS.lock();
    guard.as_mut().is_some_and(|holds| holds.defer(physical))
}

/// Initialise frame management from the boot map within the full architectural direct map.
pub fn init(hhdm_offset: u64, map: &[MemoryRegion]) -> Result<FrameStats, FrameInitError> {
    init_in_direct_map(
        hhdm_offset,
        map,
        DirectMap::new(0, DIRECT_MAP_PHYSICAL_LIMIT),
    )
}

/// Initialise frame management using only RAM covered by the active direct map.
///
/// Allocator descriptor, counter and header storage is reserved from accessible eligible RAM
/// before the pool is published. Eligible RAM outside `direct_map` is reported but not managed.
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
pub fn init_in_direct_map(
    hhdm_offset: u64,
    map: &[MemoryRegion],
    direct_map: DirectMap,
) -> Result<FrameStats, FrameInitError> {
    if !hhdm_offset.is_multiple_of(PAGE_SIZE) || hhdm_offset == 0 {
        return Err(FrameInitError::BadHhdm);
    }
    if ALLOCATOR.lock().is_some() {
        return Ok(stats());
    }
    if map.is_empty() {
        return Err(FrameInitError::EmptyMap);
    }
    if direct_map.base >= direct_map.end
        || !direct_map.base.is_multiple_of(PAGE_SIZE)
        || !direct_map.end.is_multiple_of(PAGE_SIZE)
    {
        return Err(FrameInitError::BadDirectMap);
    }

    let mut runs = [plan::Run {
        base_frame: 0,
        frame_count: 0,
        reserved: false,
    }; bootstrap::MAX_FRAME_RUNS];
    let (run_count, eligible_frames) = bootstrap::collect_frame_runs(map, direct_map, &mut runs)?;
    if run_count == 0 {
        return Err(FrameInitError::NoUsableRegion);
    }
    let eligible_bytes = eligible_frames
        .checked_mul(PAGE_SIZE)
        .ok_or(FrameInitError::Overflow)?;
    let planned = plan::plan::<ORDERS>(&runs[..run_count]).map_err(bootstrap::plan_error)?;
    let accessible_bytes = planned
        .eligible_frames
        .checked_mul(PAGE_SIZE)
        .ok_or(FrameInitError::Overflow)?;
    let metadata_bytes = planned
        .metadata_frames
        .checked_mul(PAGE_SIZE)
        .ok_or(FrameInitError::Overflow)?;
    let (pool, holds) = bootstrap::build_pool_and_holds(&planned, &runs[..run_count], hhdm_offset)?;
    let initial = pool.stats();
    kprintln!(
        "frames: eligible={} MiB accessible={} MiB managed={} MiB reserved={} MiB metadata={} KiB zones={} free={} MiB highest=0x{:x}",
        eligible_bytes >> 20,
        accessible_bytes >> 20,
        initial.total.saturating_mul(PAGE_SIZE) >> 20,
        initial.reserved.saturating_mul(PAGE_SIZE) >> 20,
        metadata_bytes >> 10,
        initial.zones,
        initial.free.saturating_mul(PAGE_SIZE) >> 20,
        initial.highest_frame.unwrap_or(0)
    );

    let percpu = PERCPU_ENABLED.load(Ordering::Acquire);
    let cache = Cache::new(
        NCPUS,
        LOW_WATERMARK,
        HIGH_WATERMARK,
        REFILL_BATCH,
        DRAIN_BATCH,
    );
    let usable_regions = map
        .iter()
        .filter(|region| region.kind() == Some(MemoryKind::Usable))
        .count() as u64;
    *FRAME_HOLDS.lock() = Some(holds);
    HHDM_OFFSET.store(hhdm_offset, Ordering::Release);
    *ALLOCATOR.lock() = Some(State {
        pool,
        cache,
        percpu,
        usable_regions,
        eligible_bytes,
        accessible_bytes,
        metadata_bytes,
    });
    Ok(stats())
}

/// Enable or disable the per-CPU frame magazines (`frames_percpu=off` disables them).
pub fn set_percpu_enabled(enabled: bool) {
    PERCPU_ENABLED.store(enabled, Ordering::Release);
    // Canonical lock order is holds -> allocator -> local magazine.
    let mut state = ALLOCATOR.lock();
    if let Some(state) = state.as_mut() {
        for (cpu, magazine) in LOCAL.iter().enumerate() {
            let mut local = magazine.lock();
            while let Some(frame) = local.pop(cpu) {
                let _ = state.pool.free_frame(frame);
            }
        }
        // Drain anything already cached so the disabled path starts from the pool.
        while let Some(frame) = state.cache.pop_any() {
            let _ = state.pool.free_frame(frame);
        }
        state.percpu = enabled;
    }
}

/// Allocate one frame and record its identity for cold retirement-order decoding.
pub fn alloc_frame() -> Option<PhysAddr> {
    let frame = alloc_frame_inner();
    if let Some(frame) = frame {
        record_allocation_event(frame);
    }
    frame
}

/// Allocate one frame.
///
/// A local-magazine hit is served without the global allocator lock; a miss refills one bounded
/// batch from the per-CPU cache under that lock (FreeBSD `uma_zalloc_arg`/`cache_alloc_item`).
fn alloc_frame_inner() -> Option<PhysAddr> {
    let cpu = crate::sched::smp::percpu::this_cpu();
    if PERCPU_ENABLED.load(Ordering::Acquire)
        && let Some(magazine) = LOCAL.get(cpu)
    {
        {
            let mut local = magazine.lock();
            if let Some(number) = local.pop(cpu) {
                local.hits = local.hits.saturating_add(1);
                return number.checked_mul(PAGE_SIZE).map(PhysAddr);
            }
            local.misses = local.misses.saturating_add(1);
        }
        // Canonical lock order: allocator before the local magazine.
        let mut guard = ALLOCATOR.lock();
        let state = guard.as_mut()?;
        if state.percpu {
            let mut local = magazine.lock();
            if let Some(number) = local.pop(cpu) {
                local.hits = local.hits.saturating_add(1);
                state.note_pressure();
                return number.checked_mul(PAGE_SIZE).map(PhysAddr);
            }
            let mut filled = 0usize;
            while filled < LOCAL_CAP {
                match state.cache.alloc(&mut state.pool, cpu) {
                    Ok(number) => {
                        if !local.push(cpu, number) {
                            state.cache.free(&mut state.pool, cpu, number);
                            break;
                        }
                        filled = filled.saturating_add(1);
                    }
                    Err(_) => break,
                }
            }
            local.refills = local.refills.saturating_add(1);
            state.note_pressure();
            if let Some(number) = local.pop(cpu) {
                local.hits = local.hits.saturating_add(1);
                return number.checked_mul(PAGE_SIZE).map(PhysAddr);
            }
            return None;
        }
        let frame = state.pool.alloc_frame().ok();
        state.note_pressure();
        return frame.and_then(|number| number.checked_mul(PAGE_SIZE).map(PhysAddr));
    }
    let mut guard = ALLOCATOR.lock();
    let state = guard.as_mut()?;
    let frame = if state.percpu {
        state.cache.alloc(&mut state.pool, cpu).ok()
    } else {
        state.pool.alloc_frame().ok()
    };
    state.note_pressure();
    frame.and_then(|number| number.checked_mul(PAGE_SIZE).map(PhysAddr))
}

/// Local-magazine counters `(hits, misses, refills, cached_frames)` across all CPUs.
pub fn local_stats() -> (u64, u64, u64, usize) {
    let mut hits = 0u64;
    let mut misses = 0u64;
    let mut refills = 0u64;
    let mut cached = 0usize;
    for magazine in &LOCAL {
        let local = magazine.lock();
        hits = hits.saturating_add(local.hits);
        misses = misses.saturating_add(local.misses);
        refills = refills.saturating_add(local.refills);
        cached = cached.saturating_add(local.len);
    }
    (hits, misses, refills, cached)
}

/// Local-magazine allocation hits since boot.
pub fn local_hits() -> u64 {
    local_stats().0
}

/// Cycles from the boot-stable counter; used only to measure the batch lock window.
#[cfg(target_arch = "x86_64")]
fn read_cycles() -> u64 {
    // SAFETY: RDTSC is readable at ring 0 and has no memory operand.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[cfg(target_arch = "aarch64")]
fn read_cycles() -> u64 {
    let value: u64;
    // SAFETY: CNTPCT_EL0 is readable at EL1; ISB orders the read against prior table writes.
    unsafe {
        core::arch::asm!("isb", "mrs {}, cntpct_el0", out(reg) value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn read_cycles() -> u64 {
    0
}

/// Batched allocation statistics `(calls, frames, wait_cycles, hold_cycles)`.
pub fn batch_stats() -> (u64, u64, u64, u64) {
    (
        BATCH_CALLS.load(Ordering::Acquire),
        BATCH_FRAMES.load(Ordering::Acquire),
        BATCH_WAIT_CYCLES.load(Ordering::Acquire),
        BATCH_HOLD_CYCLES.load(Ordering::Acquire),
    )
}

/// Frame-release statistics `(batches, frames, global_lock_acquisitions)`.
pub fn release_stats() -> (u64, u64, u64) {
    (
        RELEASE_BATCHES.load(Ordering::Acquire),
        RELEASE_FRAMES.load(Ordering::Acquire),
        RELEASE_LOCKS.load(Ordering::Acquire),
    )
}

/// Allocate up to `frames.len()` frames under one allocator lock and zero them afterwards.
///
/// Returns how many frames were filled. The lock is held only for the allocation walk; zeroing
/// happens after it is released so a large batch does not extend the critical section. A partial
/// result is valid and the caller maps exactly the returned frames (FreeBSD `vm_page_alloc`
/// batching; NetBSD `uvm_pagealloc`).
pub fn alloc_zeroed_batch(frames: &mut [PhysAddr]) -> usize {
    if frames.is_empty() {
        return 0;
    }
    let cpu = crate::sched::smp::percpu::this_cpu();
    let mut count = 0usize;
    // Consult this CPU's local magazine first: a warmed frame is returned without the global
    // allocator lock (FreeBSD `uma_zalloc_arg`/`cache_alloc_item`).
    if PERCPU_ENABLED.load(Ordering::Acquire)
        && let Some(magazine) = LOCAL.get(cpu)
    {
        let mut local = magazine.lock();
        while count < frames.len() {
            let Some(number) = local.pop(cpu) else {
                break;
            };
            let Some(physical) = number.checked_mul(PAGE_SIZE).map(PhysAddr) else {
                let _ = local.push(cpu, number);
                break;
            };
            local.hits = local.hits.saturating_add(1);
            if let Some(slot) = frames.get_mut(count) {
                *slot = physical;
            }
            count = count.saturating_add(1);
            BATCH_LOCAL_FRAMES.fetch_add(1, Ordering::AcqRel);
        }
    }

    let mut wait_cycles = 0u64;
    let mut hold_cycles = 0u64;
    if count < frames.len() {
        let wait_start = read_cycles();
        let mut guard = ALLOCATOR.lock();
        let wait_end = read_cycles();
        let Some(state) = guard.as_mut() else {
            drop(guard);
            // The allocator is not initialised: return the frames already taken from the local
            // magazine instead of leaking them.
            if let Some(magazine) = LOCAL.get(cpu) {
                let mut local = magazine.lock();
                for slot in frames.iter().take(count) {
                    let _ = local.push(cpu, slot.0 / PAGE_SIZE);
                }
            }
            return 0;
        };
        let mut offset = count;
        while offset < frames.len() {
            let frame = if state.percpu {
                state.cache.alloc(&mut state.pool, cpu)
            } else {
                state.pool.alloc_frame()
            };
            let Ok(number) = frame else {
                break;
            };
            let Some(physical) = number.checked_mul(PAGE_SIZE).map(PhysAddr) else {
                if state.percpu {
                    state.cache.free(&mut state.pool, cpu, number);
                } else {
                    let _ = state.pool.free_frame(number);
                }
                break;
            };
            if let Some(slot) = frames.get_mut(offset) {
                *slot = physical;
            }
            offset = offset.saturating_add(1);
        }
        count = offset;
        state.note_pressure();
        let hold_end = read_cycles();
        drop(guard);
        wait_cycles = wait_end.saturating_sub(wait_start);
        hold_cycles = hold_end.saturating_sub(wait_end);
    }

    BATCH_CALLS.fetch_add(1, Ordering::AcqRel);
    BATCH_WAIT_CYCLES.fetch_add(wait_cycles, Ordering::AcqRel);
    BATCH_HOLD_CYCLES.fetch_add(hold_cycles, Ordering::AcqRel);

    let mut zeroed = 0usize;
    for frame in frames.iter().take(count) {
        let pointer = phys_to_virt(*frame);
        if pointer.is_null() {
            break;
        }
        // SAFETY: `frame` is freshly allocated and the HHDM maps it writable.
        unsafe {
            core::ptr::write_bytes(pointer, 0, PAGE_SIZE as usize);
        }
        zeroed = zeroed.saturating_add(1);
    }
    if zeroed != count {
        for frame in frames.iter().take(count) {
            let _ = free_frame(*frame);
        }
        return 0;
    }
    BATCH_FRAMES.fetch_add(count as u64, Ordering::AcqRel);
    count
}

/// Zero an owned frame through the direct mapping.
fn zero_allocation(phys: PhysAddr) -> Option<PhysAddr> {
    let pointer = phys_to_virt(phys);
    if pointer.is_null() {
        let _ = free_frame(phys);
        return None;
    }
    // SAFETY: `phys` is a freshly allocated frame and the HHDM maps it writable.
    unsafe {
        core::ptr::write_bytes(pointer, 0, PAGE_SIZE as usize);
    }
    Some(phys)
}

/// Allocate one frame and zero it through the HHDM.
pub fn alloc_zeroed_frame() -> Option<PhysAddr> {
    zero_allocation(alloc_frame()?)
}

/// Allocate one frame for a page table and return its exclusive construction token.
pub(crate) fn alloc_zeroed_table_frame() -> Option<(PhysAddr, TableToken)> {
    // Claim construction ownership while the frame is still hidden behind both locks so a
    // competing generic free can never observe a fresh allocation as an ordinary frame.
    let physical = {
        let mut holds = FRAME_HOLDS.lock();
        let physical = alloc_frame()?;
        test_release_pause_point(physical.0);
        let claimed = holds.as_mut().is_some_and(|table| {
            table.transition_table(physical.0, TABLE_NORMAL, TABLE_CONSTRUCTION)
        });
        if !claimed {
            let stale_table = holds
                .as_ref()
                .and_then(|table| table.table_state(physical.0))
                .is_some_and(|state| state != TABLE_NORMAL);
            drop(holds);
            if !stale_table {
                let _ = free_frame(physical);
            }
            return None;
        }
        physical
    };
    let token = TableToken {
        frame: physical,
        phase: TableTokenPhase::Construction,
    };
    let pointer = phys_to_virt(physical);
    if pointer.is_null() {
        let _ = free_unlinked_table_frame(physical, token);
        return None;
    }
    // SAFETY: `physical` is a freshly claimed construction frame and the HHDM maps it writable.
    unsafe {
        core::ptr::write_bytes(pointer, 0, PAGE_SIZE as usize);
    }
    Some((physical, token))
}

fn table_state(physical: u64) -> Option<u8> {
    FRAME_HOLDS
        .lock()
        .as_ref()
        .and_then(|holds| holds.table_state(physical))
}

fn transition_table_state(physical: u64, expected: u8, next: u8) -> bool {
    FRAME_HOLDS
        .lock()
        .as_mut()
        .is_some_and(|holds| holds.transition_table(physical, expected, next))
}

/// Publish a construction root table directly to live ownership.
pub(crate) fn mark_table_live(frame: PhysAddr, token: TableToken) -> bool {
    if token.phase != TableTokenPhase::Construction || token.frame != frame {
        return false;
    }
    transition_table_state(frame.0, TABLE_CONSTRUCTION, TABLE_LIVE)
}

/// Admit a construction table before publication, consuming its construction token.
pub(crate) fn admit_table_frame(
    frame: PhysAddr,
    token: TableToken,
) -> Result<TableToken, (PhysAddr, TableToken)> {
    if token.phase != TableTokenPhase::Construction || token.frame != frame {
        return Err((frame, token));
    }
    if !transition_table_state(frame.0, TABLE_CONSTRUCTION, TABLE_ADMITTED) {
        return Err((frame, token));
    }
    Ok(TableToken {
        frame,
        phase: TableTokenPhase::Admitted,
    })
}

/// Roll back a prepublication admission, recovering the construction token.
pub(crate) fn rollback_admitted_frame(
    frame: PhysAddr,
    token: TableToken,
) -> Result<TableToken, (PhysAddr, TableToken)> {
    if token.phase != TableTokenPhase::Admitted || token.frame != frame {
        return Err((frame, token));
    }
    if !transition_table_state(frame.0, TABLE_ADMITTED, TABLE_CONSTRUCTION) {
        return Err((frame, token));
    }
    Ok(TableToken {
        frame,
        phase: TableTokenPhase::Construction,
    })
}

/// Consume the admission right immediately before a parent link publishes the table.
pub(crate) fn publish_admitted_frame(frame: PhysAddr, token: TableToken) -> bool {
    if token.phase != TableTokenPhase::Admitted || token.frame != frame {
        return false;
    }
    transition_table_state(frame.0, TABLE_ADMITTED, TABLE_LIVE)
}

/// Mark a live table frame detached under a validated root-retirement teardown authority.
///
/// The returned token is the exclusive rollback capability for this detachment.
pub(crate) fn mark_table_detached(
    authority: &crate::memory::table_retire::RetirementDetachAuthority<'_>,
    frame: PhysAddr,
) -> Option<TableToken> {
    let token = detach_live_table(frame);
    if token.is_some() {
        record_retirement_event(
            authority.trace_context(),
            frame,
            RetirementEventKind::ParentUnlink,
            0,
        );
    }
    token
}

/// Mark a live table frame detached under a bound removal owner's mapper authority.
///
/// The returned token is the exclusive rollback capability for this detachment.
pub(crate) fn mark_table_detached_for_removal(
    _authority: &crate::memory::paging::RemovalDetachAuthority,
    frame: PhysAddr,
) -> Option<TableToken> {
    let token = detach_live_table(frame);
    if token.is_some() {
        record_retirement_event(
            current_retirement_trace_context(),
            frame,
            RetirementEventKind::ParentUnlink,
            0,
        );
    }
    token
}

fn detach_live_table(frame: PhysAddr) -> Option<TableToken> {
    if !transition_table_state(frame.0, TABLE_LIVE, TABLE_DETACHED) {
        return None;
    }
    Some(TableToken {
        frame,
        phase: TableTokenPhase::Detached,
    })
}

/// Restore a just-detached table frame when the parent entry could not be cleared.
pub(crate) fn mark_table_reattached(frame: PhysAddr, token: TableToken) -> bool {
    if token.phase != TableTokenPhase::Detached || token.frame != frame {
        return false;
    }
    transition_table_state(frame.0, TABLE_DETACHED, TABLE_LIVE)
}

/// Free a never-linked construction table frame, consuming its exclusive token.
///
/// Validation errors return the still-unconsumed token so a caller testing a mismatched frame
/// can recover its own construction allocation; a token accepted into the release transition is
/// consumed before the non-freeable commit begins.
pub(crate) fn free_unlinked_table_frame(
    frame: PhysAddr,
    token: TableToken,
) -> Result<(), (FreeError, TableToken)> {
    if !frame.0.is_multiple_of(PAGE_SIZE)
        || token.phase != TableTokenPhase::Construction
        || token.frame != frame
    {
        return Err((FreeError::TableOwned, token));
    }
    RELEASE_LOCKS.fetch_add(1, Ordering::AcqRel);
    RELEASE_BATCHES.fetch_add(1, Ordering::AcqRel);
    let mut holds = FRAME_HOLDS.lock();
    let mut allocator = ALLOCATOR.lock();
    let Some(table) = holds.as_mut() else {
        return Err((FreeError::TableOwned, token));
    };
    if !table.transition_table(frame.0, TABLE_CONSTRUCTION, TABLE_RELEASING) {
        return Err((FreeError::TableOwned, token));
    }
    test_release_pause_point(frame.0);
    if test_unlinked_release_rejected() {
        let _ = table.transition_table(frame.0, TABLE_RELEASING, TABLE_CONSTRUCTION);
        return Err((
            FreeError::FaultInjection,
            TableToken {
                frame,
                phase: TableTokenPhase::Construction,
            },
        ));
    }
    if let Some(error) = take_allocator_rejection(&TEST_UNLINKED_ALLOCATOR_ERROR) {
        let _ = table.transition_table(frame.0, TABLE_RELEASING, TABLE_CONSTRUCTION);
        return Err((
            error,
            TableToken {
                frame,
                phase: TableTokenPhase::Construction,
            },
        ));
    }
    let result = match allocator.as_mut() {
        Some(state) => free_in_allocator(state, frame),
        None => Err(FreeError::OutOfRange),
    };
    match result {
        Ok(()) => {
            if table.transition_table(frame.0, TABLE_RELEASING, TABLE_NORMAL) {
                Ok(())
            } else {
                Err((FreeError::ReleasedUnnormalized, TableToken::default()))
            }
        }
        Err(error) => {
            if table.transition_table(frame.0, TABLE_RELEASING, TABLE_CONSTRUCTION) {
                Err((
                    error,
                    TableToken {
                        frame,
                        phase: TableTokenPhase::Construction,
                    },
                ))
            } else {
                let _ = table.transition_table(frame.0, TABLE_RELEASING, TABLE_QUARANTINED);
                Err((error, TableToken::default()))
            }
        }
    }
}

/// Move a table-owned frame into terminal quarantine ownership.
///
/// Accepts every non-normal, non-quarantined table phase. Returns false when the identity is not
/// a table frame or was already quarantined; the caller records only a successful transition in
/// the fixed quarantine ledger.
pub(crate) fn quarantine_table_frame(frame: PhysAddr) -> bool {
    let mut holds = FRAME_HOLDS.lock();
    let Some(table) = holds.as_mut() else {
        return false;
    };
    let Some(state) = table.table_state(frame.0) else {
        return false;
    };
    if !matches!(
        state,
        TABLE_CONSTRUCTION | TABLE_ADMITTED | TABLE_LIVE | TABLE_DETACHED | TABLE_RELEASING
    ) {
        return false;
    }
    table.transition_table(frame.0, state, TABLE_QUARANTINED)
}

/// Release one bounded validated detached table batch through the kernel retirement authority.
///
/// Every frame must be in the `Detached` state; generic/copy-derived addresses outside a
/// validated owner are rejected without entering the allocator. The table state stays in the
/// non-freeable releasing phase across the allocator commit under the same holds -> allocator
/// lock order used by generic frees. Rejected frame identities are returned in fixed inline
/// storage for quarantine after the locks have been released.
pub(crate) fn release_table_frames(
    authority: &crate::memory::table_retire::TableReleaseAuthority,
    frames: &[PhysAddr],
) -> (usize, RejectedTableBatch) {
    let mut freed = 0usize;
    let mut rejected = RejectedTableBatch::new();
    if frames.is_empty() {
        return (0, rejected);
    }
    RELEASE_LOCKS.fetch_add(1, Ordering::AcqRel);
    RELEASE_BATCHES.fetch_add(1, Ordering::AcqRel);
    let mut holds = FRAME_HOLDS.lock();
    let mut allocator = ALLOCATOR.lock();
    let count = frames.len().min(TABLE_RELEASE_BATCH);
    let batch = frames.get(..count).unwrap_or(&[]);
    for (index, frame) in batch.iter().enumerate() {
        if batch
            .get(..index)
            .unwrap_or(&[])
            .iter()
            .any(|prior| prior == frame)
        {
            let _ = rejected.push(*frame, FrameRejectionKind::Duplicate);
            continue;
        }
        let detached_state = frame.0.is_multiple_of(PAGE_SIZE)
            && holds.as_ref().and_then(|table| table.table_state(frame.0)) == Some(TABLE_DETACHED);
        if !detached_state {
            let _ = rejected.push(*frame, FrameRejectionKind::NotDetached);
            continue;
        }
        if test_release_rejected() {
            let quarantined = holds.as_mut().is_some_and(|table| {
                table.transition_table(frame.0, TABLE_DETACHED, TABLE_QUARANTINED)
            });
            let kind = if quarantined {
                FrameRejectionKind::RetainedInjected
            } else {
                FrameRejectionKind::NotDetached
            };
            let _ = rejected.push(*frame, kind);
            continue;
        }
        let accepted = holds
            .as_mut()
            .is_some_and(|table| table.transition_table(frame.0, TABLE_DETACHED, TABLE_RELEASING));
        if !accepted {
            let _ = rejected.push(*frame, FrameRejectionKind::NotDetached);
            continue;
        }
        test_release_pause_point(frame.0);
        let result = match take_allocator_rejection(&TEST_RELEASE_ALLOCATOR_ERROR) {
            Some(error) => Err(error),
            None => match allocator.as_mut() {
                Some(state) => free_in_allocator(state, *frame),
                None => Err(FreeError::OutOfRange),
            },
        };
        match result {
            Ok(()) => {
                let normalized = holds.as_mut().is_some_and(|table| {
                    table.transition_table(frame.0, TABLE_RELEASING, TABLE_NORMAL)
                });
                record_retirement_event(
                    authority.trace_context(),
                    *frame,
                    RetirementEventKind::AllocatorRelease,
                    u64::from(!normalized),
                );
                if normalized {
                    freed = freed.saturating_add(1);
                } else {
                    let _ = rejected.push(*frame, FrameRejectionKind::ReleasedUnnormalized);
                }
            }
            Err(error) => {
                let reverted = holds.as_mut().is_some_and(|table| {
                    table.transition_table(frame.0, TABLE_RELEASING, TABLE_DETACHED)
                });
                // A rejected identity is terminal: transition to quarantined state so a duplicate
                // or later release attempt cannot release the same frame after reporting it.
                let _ = if reverted {
                    holds.as_mut().is_some_and(|table| {
                        table.transition_table(frame.0, TABLE_DETACHED, TABLE_QUARANTINED)
                    })
                } else {
                    holds.as_mut().is_some_and(|table| {
                        table.transition_table(frame.0, TABLE_RELEASING, TABLE_QUARANTINED)
                    })
                };
                let _ = rejected.push(*frame, FrameRejectionKind::NotAllocated(error));
            }
        }
    }
    (freed, rejected)
}

/// True when `frame` is currently owned by a live, construction or detached table role.
pub(crate) fn is_table_frame(frame: PhysAddr) -> bool {
    table_state(frame.0).is_some_and(|state| state != TABLE_NORMAL)
}

fn free_in_allocator(state: &mut State, phys: PhysAddr) -> Result<(), FreeError> {
    if !phys.0.is_multiple_of(PAGE_SIZE) {
        return Err(FreeError::OutOfRange);
    }
    let result = state.free(phys.0 / PAGE_SIZE);
    if result.is_ok() {
        RELEASE_FRAMES.fetch_add(1, Ordering::AcqRel);
    }
    result
}

/// Check the reserve and allocate under the same buddy lock/// Check the reserve and allocate under the same buddy lock, so concurrent
/// speculative fills also stop above the normal low-water minimum.
pub(crate) fn alloc_forward_frame() -> Option<PhysAddr> {
    let physical = {
        let mut state = ALLOCATOR.lock();
        let state = state.as_mut()?;
        if state.pool.free_frames() <= state.free_minimum() {
            return None;
        }
        let number = state.pool.alloc_frame().ok()?;
        PhysAddr(number.checked_mul(PAGE_SIZE)?)
    };
    zero_allocation(physical)
}

/// Return every frame stranded in a local magazine to the buddy.
///
/// A contiguous run cannot use frames that a CPU is holding in its local magazine, so the
/// pressure path drains them first (FreeBSD `cache_drain` bounds the per-CPU bucket before the
/// zone allocates). The caller holds the allocator lock; locking order is allocator -> magazine.
fn drain_local_magazines(state: &mut State) -> u64 {
    let mut drained = 0u64;
    for (cpu, magazine) in LOCAL.iter().enumerate() {
        let mut local = magazine.lock();
        if local.len == 0 {
            continue;
        }
        let mut moved = 0u64;
        while let Some(frame) = local.pop(cpu) {
            if state.pool.free_frame(frame).is_ok() {
                moved = moved.saturating_add(1);
            }
        }
        if moved > 0 {
            MAGAZINE_DRAINS.fetch_add(1, Ordering::AcqRel);
            MAGAZINE_DRAINED.fetch_add(moved, Ordering::AcqRel);
            drained = drained.saturating_add(moved);
        }
    }
    drained
}

/// Allocate `pages` contiguous frames whose first frame is `align_pages`-aligned and whose last
/// frame is below `max_frame` (the DMA mask expressed in frame numbers).
pub fn alloc_contiguous(pages: u64, align_pages: u64, max_frame: u64) -> Option<PhysAddr> {
    alloc_contiguous_range(pages, align_pages, 0, max_frame)
}

/// Allocate contiguous frames wholly within `[min_frame, max_frame)`.
pub fn alloc_contiguous_range(
    pages: u64,
    align_pages: u64,
    min_frame: u64,
    max_frame: u64,
) -> Option<PhysAddr> {
    let frame = alloc_contiguous_range_inner(pages, align_pages, min_frame, max_frame);
    if let Some(frame) = frame {
        record_allocation_event(frame);
    }
    frame
}

fn alloc_contiguous_range_inner(
    pages: u64,
    align_pages: u64,
    min_frame: u64,
    max_frame: u64,
) -> Option<PhysAddr> {
    // Return stranded local frames first so their physical space is visible to the contiguous
    // walk; the drain is bounded by the magazine capacity and CPU count.
    let mut guard = ALLOCATOR.lock();
    let state = guard.as_mut()?;
    let _ = drain_local_magazines(state);
    let result = state
        .pool
        .alloc_contiguous_range(pages, align_pages, min_frame, max_frame)
        .ok()
        .map(|frame| PhysAddr(frame.saturating_mul(PAGE_SIZE)));
    state.note_pressure();
    result
}

/// Result of the bounded frame-cache probe used by the S929 guest test.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCacheReport {
    /// Frames filled by the bounded batch allocation.
    pub batch_frames: usize,
    /// Frames the batch took from the local magazine.
    pub batch_local: usize,
    /// Frames the batch had to take from the central allocator.
    pub batch_global: usize,
    /// Every batch frame was zeroed.
    pub batch_zeroed: bool,
    /// The contiguous allocation succeeded.
    pub contiguous_ok: bool,
    /// Local magazine frames seen before the contiguous drain.
    pub stranded_before: usize,
    /// Frames the contiguous drain returned to the buddy.
    pub drained: u64,
    /// Local magazine frames after the contiguous drain.
    pub stranded_after: usize,
    /// Probe frames released at the end.
    pub freed: usize,
}

/// Probe the bounded batch and contiguous pressure paths; every resource is released.
pub fn cache_probe() -> FrameCacheReport {
    let mut report = FrameCacheReport::default();
    let Some(anchor) = alloc_frame() else {
        return report;
    };

    // Batch allocation must consult the local magazine: the anchor's refill left it populated.
    let local_before = BATCH_LOCAL_FRAMES.load(Ordering::Acquire);
    let mut batch = [PhysAddr(0); 8];
    let count = alloc_zeroed_batch(&mut batch);
    report.batch_frames = count;
    report.batch_local = usize::try_from(
        BATCH_LOCAL_FRAMES
            .load(Ordering::Acquire)
            .saturating_sub(local_before),
    )
    .unwrap_or(0);
    report.batch_global = count.saturating_sub(report.batch_local);
    report.batch_zeroed = match batch.first() {
        Some(frame) if count > 0 => {
            let pointer = phys_to_virt(*frame);
            if pointer.is_null() {
                false
            } else {
                let mut zeroed = true;
                let mut offset = 0usize;
                while offset < PAGE_SIZE as usize {
                    // SAFETY: `frame` is a freshly allocated frame and the HHDM maps it writable.
                    if unsafe { *pointer.add(offset) } != 0 {
                        zeroed = false;
                        break;
                    }
                    offset = offset.saturating_add(1);
                }
                zeroed
            }
        }
        _ => false,
    };

    // Refill the local magazine, then require the contiguous path to drain it under pressure.
    let stranded_anchor = alloc_frame();
    report.stranded_before = local_stats().3;
    let drained_before = MAGAZINE_DRAINED.load(Ordering::Acquire);
    let run = alloc_contiguous(8, 1, u64::MAX / PAGE_SIZE);
    report.contiguous_ok = run.is_some();
    report.drained = MAGAZINE_DRAINED
        .load(Ordering::Acquire)
        .saturating_sub(drained_before);
    report.stranded_after = local_stats().3;

    let mut freed = 0usize;
    if let Some(run) = run {
        let mut page = 0u64;
        while page < 8 {
            if free_frame(PhysAddr(
                run.0.saturating_add(page.saturating_mul(PAGE_SIZE)),
            ))
            .is_ok()
            {
                freed = freed.saturating_add(1);
            }
            page = page.saturating_add(1);
        }
    }
    if let Some(frames) = batch.get(..count) {
        freed = freed.saturating_add(free_batch(frames).freed);
    }
    if let Some(frame) = stranded_anchor
        && free_frame(frame).is_ok()
    {
        freed = freed.saturating_add(1);
    }
    if free_frame(anchor).is_ok() {
        freed = freed.saturating_add(1);
    }
    report.freed = freed;
    report
}

/// Free one ordinary frame.
///
/// Page-table frames in construction, live or detached states are rejected; only the
/// confined construction-unwind or validated retirement paths may return them to the pool.
pub fn free_frame(phys: PhysAddr) -> Result<(), FreeError> {
    if !phys.0.is_multiple_of(PAGE_SIZE) {
        return Err(FreeError::OutOfRange);
    }
    RELEASE_LOCKS.fetch_add(1, Ordering::AcqRel);
    RELEASE_BATCHES.fetch_add(1, Ordering::AcqRel);
    // One consistent lock order serializes table ownership transitions, table claims/returns and
    // generic frees: frame holds first, then allocator.
    let holds = FRAME_HOLDS.lock();
    if holds
        .as_ref()
        .and_then(|table| table.table_state(phys.0))
        .is_some_and(|state| state != TABLE_NORMAL)
    {
        return Err(FreeError::TableOwned);
    }
    let mut state = ALLOCATOR.lock();
    let state = state.as_mut().ok_or(FreeError::OutOfRange)?;
    free_in_allocator(state, phys)
}

/// Free a bounded batch of ordinary frames under one global allocator lock.
///
/// Callers pass at most [`FREE_BATCH_CAPACITY`] frames per batch. Table-owned frames are refused
/// without claiming ordinary ownership; invalid or already-free frames are reported as not
/// allocated. Every rejected identity is returned in fixed inline storage with its per-frame
/// disposition so only proven retained frames are quarantined by the caller.
pub fn free_batch(frames: &[PhysAddr]) -> FreeBatchResult {
    let mut result = FreeBatchResult::default();
    if frames.is_empty() {
        return result;
    }
    debug_assert!(frames.len() <= FREE_BATCH_CAPACITY);
    RELEASE_LOCKS.fetch_add(1, Ordering::AcqRel);
    RELEASE_BATCHES.fetch_add(1, Ordering::AcqRel);
    let holds = FRAME_HOLDS.lock();
    let mut state = ALLOCATOR.lock();
    let Some(state) = state.as_mut() else {
        for physical in frames {
            let _ = result.rejected.push(
                *physical,
                FrameRejectionKind::NotAllocated(FreeError::OutOfRange),
            );
        }
        return result;
    };
    for (index, physical) in frames.iter().enumerate() {
        if frames
            .get(..index)
            .unwrap_or(&[])
            .iter()
            .any(|prior| prior == physical)
        {
            let _ = result
                .rejected
                .push(*physical, FrameRejectionKind::Duplicate);
            continue;
        }
        if !physical.0.is_multiple_of(PAGE_SIZE) {
            let _ = result.rejected.push(
                *physical,
                FrameRejectionKind::NotAllocated(FreeError::OutOfRange),
            );
            continue;
        }
        if holds
            .as_ref()
            .and_then(|table| table.table_state(physical.0))
            .is_some_and(|state| state != TABLE_NORMAL)
        {
            let _ = result
                .rejected
                .push(*physical, FrameRejectionKind::TableOwned);
            continue;
        }
        match free_in_allocator(state, *physical) {
            Ok(()) => result.freed = result.freed.saturating_add(1),
            Err(error) => {
                let _ = result
                    .rejected
                    .push(*physical, FrameRejectionKind::NotAllocated(error));
            }
        }
    }
    result
}

impl State {
    fn free_minimum(&self) -> u64 {
        let stats = self.pool.stats();
        let (low, _) = raven_pager::residency::watermarks(
            stats.total.saturating_sub(stats.reserved),
            crate::sched::smp::online_cpus(),
        );
        low
    }

    fn note_pressure(&self) {
        if self.pool.free_frames() < self.free_minimum() {
            request_reclaim();
        }
    }

    fn free(&mut self, frame: u64) -> Result<(), FreeError> {
        self.free_with_policy(frame, true)
    }

    fn free_direct(&mut self, frame: u64) -> Result<(), FreeError> {
        self.free_with_policy(frame, false)
    }

    fn free_with_policy(&mut self, frame: u64, cache_eligible: bool) -> Result<(), FreeError> {
        let state = match self.pool.state(frame) {
            None => return Err(FreeError::OutOfRange),
            Some(FrameState::Free) => return Err(FreeError::DoubleFree),
            Some(state) => state,
        };
        // A frame still held by any free inventory (per-CPU cache/remote queue or local
        // magazine) is not allocated to the caller and cannot be returned again.
        if self.cache.contains(frame) || contains_local(frame) {
            return Err(FreeError::DoubleFree);
        }
        if state == FrameState::Reserved {
            // Loader/ACPI reclaim: release a managed reservation through the pool.
            return self
                .pool
                .release_frame(frame)
                .map_err(|_| FreeError::OutOfRange);
        }
        if cache_eligible && self.percpu {
            let cpu = crate::sched::smp::percpu::this_cpu();
            self.cache.free(&mut self.pool, cpu, frame);
        } else {
            let _ = self.pool.free_frame(frame);
        }
        Ok(())
    }
}

/// Mark `phys` as shared by one more address space.
///
/// The first share records two owners (the existing one and the new one); later shares
/// increment the count. The frame stays allocated until the count returns to zero and the last
/// owner releases it, or until that owner frees it directly.
pub fn share_frame(phys: PhysAddr) -> bool {
    let mut guard = FRAME_HOLDS.lock();
    guard.as_mut().is_some_and(|holds| holds.share(phys.0))
}

/// True when more than one address space maps `phys`.
pub fn is_shared(phys: PhysAddr) -> bool {
    let guard = FRAME_HOLDS.lock();
    guard.as_ref().is_some_and(|holds| holds.is_shared(phys.0))
}

/// Drop one shared reference to `phys`.
///
/// A count of two means one owner remains: the entry is removed and the frame is *not* freed.
/// The remaining owner frees it through its normal teardown or unmap path.
pub fn release_shared(phys: PhysAddr) {
    let mut guard = FRAME_HOLDS.lock();
    if let Some(holds) = guard.as_mut() {
        holds.release_shared(phys.0);
    }
}

/// Current allocator statistics; zeros before initialisation.
pub fn stats() -> FrameStats {
    let snapshot = {
        let state = ALLOCATOR.lock();
        state.as_ref().map(|state| {
            (
                state.pool.stats(),
                state
                    .cache
                    .cached_total()
                    .saturating_add(state.cache.remote_total()),
                state.usable_regions,
                state.percpu,
                state.eligible_bytes,
                state.accessible_bytes,
                state.metadata_bytes,
            )
        })
    };
    let Some((
        pool,
        cache_cached,
        regions,
        percpu,
        eligible_bytes,
        accessible_bytes,
        metadata_bytes,
    )) = snapshot
    else {
        return FrameStats::default();
    };
    let cached = cache_cached.saturating_add(local_stats().3) as u64;
    let free = pool.free.saturating_add(cached);
    let accounted = pool
        .free
        .saturating_add(pool.reserved)
        .saturating_add(cached);
    FrameStats {
        total_bytes: pool.total.saturating_mul(PAGE_SIZE),
        free_bytes: free.saturating_mul(PAGE_SIZE),
        cached_bytes: cached.saturating_mul(PAGE_SIZE),
        reserved_bytes: pool.reserved.saturating_mul(PAGE_SIZE),
        allocated_bytes: pool
            .total
            .saturating_sub(accounted)
            .saturating_mul(PAGE_SIZE),
        regions,
        percpu,
        eligible_bytes,
        accessible_bytes,
        metadata_bytes,
        zones: u64::try_from(pool.zones).unwrap_or(u64::MAX),
        highest_managed_frame: pool.highest_frame,
    }
}

/// Per-CPU magazine statistics; zeros before initialisation or for an unused CPU.
pub fn cpu_stats(cpu: usize) -> CpuFrameStats {
    let state = ALLOCATOR.lock();
    match state.as_ref() {
        Some(state) if cpu < NCPUS => state.cache.cpu_stats(cpu),
        _ => CpuFrameStats::default(),
    }
}

/// Convert a physical address to its HHDM virtual pointer; null when the HHDM is unavailable.
pub fn phys_to_virt(phys: PhysAddr) -> *mut u8 {
    let hhdm = HHDM_OFFSET.load(Ordering::Acquire);
    hhdm.checked_add(phys.0)
        .map(|address| address as *mut u8)
        .unwrap_or(core::ptr::null_mut())
}

/// The HHDM base recorded at initialisation; zero before initialisation.
pub fn hhdm_offset() -> u64 {
    HHDM_OFFSET.load(Ordering::Acquire)
}

/// Free every frame in `base..base + len`, returning how many frames became free.
///
/// Frames that are already free are skipped. The range is expected to be page aligned; a
/// misaligned base frees nothing. Used to reclaim the loader's reclaimable regions.
pub fn free_range(base: u64, len: u64) -> u64 {
    if !base.is_multiple_of(PAGE_SIZE) {
        return 0;
    }
    let frames = len >> 12;
    let mut freed = 0u64;
    let holds = FRAME_HOLDS.lock();
    let mut state = ALLOCATOR.lock();
    let Some(state) = state.as_mut() else {
        return 0;
    };
    let mut offset = 0u64;
    while offset < frames {
        let frame = (base >> 12).saturating_add(offset);
        let table_owned = holds
            .as_ref()
            .and_then(|table| table.table_state(frame.saturating_mul(PAGE_SIZE)))
            .is_some_and(|state| state != TABLE_NORMAL);
        if !table_owned && state.free_direct(frame).is_ok() {
            freed = freed.saturating_add(1);
        }
        offset = offset.saturating_add(1);
    }
    freed
}

/// Loader/ACPI reclaim: release only frames that remain in the reserved pool state.
///
/// A wrongly classified loader region must not free a live allocation; generic returns of
/// allocated frames use [`free_range`].
pub(crate) fn reclaim_reserved_range(base: u64, len: u64) -> u64 {
    if !base.is_multiple_of(PAGE_SIZE) {
        return 0;
    }
    let frames = len >> 12;
    let mut freed = 0u64;
    let holds = FRAME_HOLDS.lock();
    let mut state = ALLOCATOR.lock();
    let Some(state) = state.as_mut() else {
        return 0;
    };
    let mut offset = 0u64;
    while offset < frames {
        let frame = (base >> 12).saturating_add(offset);
        let table_owned = holds
            .as_ref()
            .and_then(|table| table.table_state(frame.saturating_mul(PAGE_SIZE)))
            .is_some_and(|state| state != TABLE_NORMAL);
        if !table_owned
            && state.pool.state(frame) == Some(FrameState::Reserved)
            && !state.cache.contains(frame)
            && !contains_local(frame)
            && state.pool.release_frame(frame).is_ok()
        {
            freed = freed.saturating_add(1);
        }
        offset = offset.saturating_add(1);
    }
    freed
}

/// Exercise a physical frame above the former 131,072-frame span when one exists.
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
fn high_probe() -> bool {
    const LEGACY_MANAGED_FRAMES: u64 = 1 << 17;
    let snapshot = stats();
    let Some(highest) = snapshot.highest_managed_frame else {
        kprintln!("frames: high-probe skipped highest=0x0 ceiling=0x0 ok=true");
        return true;
    };
    let Some(lowest) = ALLOCATOR
        .lock()
        .as_ref()
        .and_then(|state| state.pool.stats().lowest_frame)
    else {
        kprintln!("frames: high-probe skipped highest=0x{highest:x} ceiling=0x0 ok=true");
        return true;
    };
    let Some(ceiling) = lowest.checked_add(LEGACY_MANAGED_FRAMES) else {
        kprintln!("frames: high-probe skipped highest=0x{highest:x} ceiling=overflow ok=true");
        return true;
    };
    if highest < ceiling {
        kprintln!("frames: high-probe skipped highest=0x{highest:x} ceiling=0x{ceiling:x} ok=true");
        return true;
    }
    let Some(physical) = alloc_contiguous_range(1, 1, ceiling, highest.saturating_add(1)) else {
        kprintln!(
            "frames: high-probe skipped highest=0x{highest:x} ceiling=0x{ceiling:x} ok=false"
        );
        return false;
    };
    let pointer = phys_to_virt(physical);
    let mut rw = false;
    if !pointer.is_null() {
        let first = pointer.cast::<u64>();
        let last = pointer.wrapping_add((PAGE_SIZE - 8) as usize).cast::<u64>();
        // SAFETY: the freshly allocated frame is mapped writable through the active HHDM.
        unsafe {
            first.write_volatile(0x5241_5645_4e50_4d4d);
            last.write_volatile(!0x5241_5645_4e50_4d4d);
            rw = first.read_volatile() == 0x5241_5645_4e50_4d4d
                && last.read_volatile() == !0x5241_5645_4e50_4d4d;
        }
    }
    let page = PagePhysAddr(physical.0);
    let pinned = pin_frames(&[page]).is_some_and(|batch| batch.holds == 1 && batch.locks == 1);
    let mut shared = false;
    if share_frame(physical) {
        shared = is_shared(physical);
        release_shared(physical);
        shared &= !is_shared(physical);
    }
    let deferred = pinned && defer_pinned_free(physical.0);
    let mut freed = false;
    if pinned {
        let mut frames = [page];
        let batch = unpin_frames(&mut frames);
        if deferred {
            freed = batch.releases == 1 && batch.freed == 1;
        } else {
            let unpinned = batch.releases == 1;
            freed = unpinned && free_frame(physical).is_ok();
        }
    } else if free_frame(physical).is_ok() {
        freed = true;
    }
    let ok = rw && pinned && shared && deferred && freed;
    kprintln!(
        "frames: high-probe frame=0x{:x} rw={} pin={} share={} freed={} ok={}",
        physical.0,
        rw,
        pinned,
        shared,
        freed,
        ok
    );
    ok
}

/// A boot-time soak of the frame allocator, run by the paging init when `frames_selftest=1`.
///
/// Exercises single-frame allocation and free with the per-CPU caches on and off, a contiguous
/// run, an out-of-memory probe, and conservation after draining. Allocation-free so it can run
/// before the heap exists.
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
pub fn selftest() -> bool {
    const SOAK_FRAMES: usize = 256;
    let mut frames = [0u64; SOAK_FRAMES];
    let mut ok = true;

    for enabled in [true, false] {
        set_percpu_enabled(enabled);
        let mut taken = 0usize;
        while taken < SOAK_FRAMES {
            match alloc_frame() {
                Some(phys) => {
                    frames[taken] = phys.0;
                    taken += 1;
                }
                None => break,
            }
        }
        // All frames distinct and page aligned.
        for i in 0..taken {
            if !frames[i].is_multiple_of(PAGE_SIZE) {
                ok = false;
            }
            for j in (i + 1)..taken {
                if frames[i] == frames[j] {
                    ok = false;
                }
            }
        }
        for frame in frames.iter().take(taken) {
            if free_frame(PhysAddr(*frame)).is_err() {
                ok = false;
            }
        }
        kprintln!(
            "frames: soak percpu={} allocated={} ok={}",
            if enabled { "on" } else { "off" },
            taken,
            ok
        );
    }

    // Contiguous run: 32 frames, 8-frame aligned, freed frame by frame as DMA teardown does.
    if let Some(run) = alloc_contiguous(32, 8, u64::MAX / PAGE_SIZE) {
        if run.0 % (8 * PAGE_SIZE) != 0 {
            ok = false;
        }
        for page in 0..32u64 {
            if free_frame(PhysAddr(run.0 + page * PAGE_SIZE)).is_err() {
                ok = false;
            }
        }
        kprintln!("frames: contiguous ok");
    } else {
        ok = false;
        kprintln!("frames: contiguous failed");
    }

    // Drain every CPU cache so the conservation check sees the buddy's real free count.
    set_percpu_enabled(false);
    let before = stats();
    let mut probe = 0usize;
    while probe < 4096 {
        let Some(phys) = alloc_frame() else {
            break;
        };
        frames[0] = phys.0;
        if free_frame(phys).is_err() {
            ok = false;
        }
        probe += 1;
    }
    let after = stats();
    if before.free_bytes != after.free_bytes {
        ok = false;
    }
    kprintln!(
        "frames: oom probe={} free_before={} free_after={} ok={}",
        probe,
        before.free_bytes,
        after.free_bytes,
        ok
    );
    ok &= high_probe();
    set_percpu_enabled(true);
    ok
}

/// Reset the hold table for host tests.
#[cfg(test)]
pub(crate) fn test_reset_holds(base: u64, count: u64) {
    let count = usize::try_from(count).expect("test frame count fits usize");
    let pins = alloc::boxed::Box::leak(alloc::vec![0u16; count].into_boxed_slice());
    let shares = alloc::boxed::Box::leak(alloc::vec![0u16; count].into_boxed_slice());
    let tables = alloc::boxed::Box::leak(alloc::vec![0u8; count].into_boxed_slice());
    let segment = HoldSegment {
        base_frame: base,
        frame_count: count as u64,
        pins,
        shares,
        tables,
    };
    let segments = alloc::boxed::Box::leak(alloc::vec![segment].into_boxed_slice());
    *FRAME_HOLDS.lock() = Some(HoldTable::new(segments).expect("test hold table"));
}
/// Current pin count and deferred-free flag for `physical` in host tests.
#[cfg(test)]
pub(crate) fn test_pin_state(physical: u64) -> (u16, bool) {
    FRAME_HOLDS
        .lock()
        .as_ref()
        .map_or((0, false), |holds| holds.pin_state(physical))
}

/// Current share count for `physical` in host tests.
#[cfg(test)]
pub(crate) fn test_share_count(physical: u64) -> u16 {
    FRAME_HOLDS
        .lock()
        .as_ref()
        .map_or(0, |holds| holds.share_count(physical))
}

#[cfg(test)]
#[path = "frame_ut.rs"]
mod tests;
