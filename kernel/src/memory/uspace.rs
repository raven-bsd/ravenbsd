// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! User address space: VMA tree, mapping, copy-on-write and teardown.
//!
//! The `raven-vma` tree owns the bookkeeping; this module links it to the `raven-rmm` mapper and
//! the global frame allocator. Each `UserAddressSpace` owns one `AddressSpace` (the page-table
//! root) plus the memory-object mappings that keep shared or private object frames alive.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use raven_kmem::{Shared as Arc, WeakShared as Weak};

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use raven_abi::errno::Errno;
#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::{USER_END, USER_MIN};
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::{USER_END, USER_MIN};
use raven_abi::types::prot;
use raven_pager::PageState;
use raven_rmm::page::{NO_EXECUTE, PRESENT};
use raven_rmm::{FreshFrameOutcome, MapError, PageFlags, PageSize, PhysAddr, VirtAddr};
use raven_vma::{Backing, PAGE_SIZE, Vma, VmaError, Vmas};

use crate::initfs;
use crate::kdebug;
use crate::memory::aslr;
use crate::memory::aspace::{AddressSpace, AddressSpaceMapper};
use crate::memory::frame;
use crate::memory::mapping_pin;
use crate::memory::paging;
use crate::memory::program_break::{BreakAction, BreakChange};
use crate::memory::root_lifecycle::{ROOT_LIFECYCLE, RootBorrow, RootIncarnation, RootLease};
use crate::memory::table_retire;
use crate::memory::temporary_root::{self, TemporaryRootOutcome};
use crate::process::handle::MemObject;
use spin::Mutex;

/// A memory-object mapping kept alongside the VMA tree for frame ownership.
pub struct ObjectMapping {
    /// Mapping identity inside this address space; survives splits, replaced on a new map.
    pub id: u64,
    /// First virtual address.
    pub start: u64,
    /// Length in bytes.
    pub len: u64,
    /// Byte offset inside the memory object.
    pub offset: u64,
    /// The object whose frames back this mapping.
    pub object: Arc<MemObject>,
    /// The exact file grant this mapping was installed from, when managed.
    pub grant: Option<Arc<crate::syscall::file_backing::FileMapGrant>>,
    /// An executable private copy tail has text authority but no pager backing.
    text_hold: Option<Arc<crate::syscall::file_backing::FileMapGrant>>,
    /// True for a shared mapping; false for a private copy-on-write mapping.
    pub shared: bool,
    /// Next virtual address expected to fault after the last supplied run.
    next_file_fault: u64,
}

/// One present leaf of a file mapping saved before an atomic `FILE_REPLACE` commit.
///
/// A private file view may already carry copy-on-write frames. Those frames are process-owned and
/// are not described by the object grant, so a failed install has to put the exact frame and leaf
/// flags back instead of remapping the object page.
#[derive(Clone, Copy)]
struct SavedFilePage {
    offset: u64,
    physical: u64,
    flags: PageFlags,
}

/// A file mapping saved before an atomic `FILE_REPLACE` commit.
///
/// The snapshot is taken under the address-space lock, the segments are unmapped, and the new
/// mapping is installed in the same lock hold. A failed install restores each saved segment,
/// including its private copy-on-write leaves, so the old file view and bytes stay mapped.
#[derive(Clone)]
pub(crate) struct SavedFileMapping {
    id: u64,
    start: u64,
    len: u64,
    offset: u64,
    prot: u8,
    max_prot: u8,
    object: Arc<MemObject>,
    grant: Option<Arc<crate::syscall::file_backing::FileMapGrant>>,
    text_hold: Option<Arc<crate::syscall::file_backing::FileMapGrant>>,
    shared: bool,
    inherit: MapInherit,
    identity: InheritIdentity,
    pages: Vec<SavedFilePage>,
}

/// How a mapping is inherited by `PROC_FORK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapInherit {
    /// The child gets a copy-on-write mapping.
    Inherit,
    /// The mapping and its pages are absent in the child (PG-14).
    NoFork,
    /// The child gets zero-filled pages at the same range (PG-14).
    ZeroOnFork,
}

/// The object a mapping was created from, kept for the `NOFORK` handle rule.
#[derive(Clone, Copy, Debug, Default)]
pub struct InheritIdentity {
    /// Raw handle value passed to `MAP` (`Handle::NONE` for anonymous memory).
    pub handle: u32,
    /// Memory-object id when the handle is a `Memory` or `BootBlob` object.
    pub object: Option<u64>,
}

/// One `NOFORK` handle the child must not receive.
#[derive(Clone, Copy, Debug)]
pub struct NoforkHandle {
    /// Raw handle value the parent used for the mapping.
    pub handle: u32,
    /// Memory-object id; `None` for objects that cannot be verified safely.
    pub object: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct InheritRange {
    start: u64,
    len: u64,
    mode: MapInherit,
    identity: InheritIdentity,
}

impl InheritRange {
    fn contains(&self, address: u64) -> bool {
        address >= self.start && address < self.start.saturating_add(self.len)
    }
}

/// A fault that must be resolved outside the address-space lock.
#[allow(dead_code)] // the `Errno` payload is diagnostic; only the pager variant is actionable
pub enum FaultError {
    /// A normal fault failure.
    Errno(Errno),
    /// A pager-backed page needs a PageIn wait.
    Pager(PagerFault),
}

/// Managed-file alias ranges per process: `(object id, VA start, length)`.
///
/// The map is keyed by process id so `Process` keeps its measured 1552-byte bound; the shrink
/// path only needs the candidate process set, then validates the live `ObjectMapping` table.
type MemAliases = Vec<(u64, u64, u64)>;
type MemAliasMap = Vec<(u64, MemAliases)>;
static MEM_ALIASES: Mutex<MemAliasMap> = Mutex::new(Vec::new());

fn alias_index(aliases: &MemAliasMap, process_id: u64) -> Result<usize, usize> {
    aliases.binary_search_by_key(&process_id, |(pid, _)| *pid)
}

/// Reserve a slot while exec can still report out-of-memory. A live process keeps its
/// slot even after unmapping its last alias, so a sibling cannot undo the reservation.
pub(crate) fn reserve_exec_aliases(process_id: u64) -> Result<(), Errno> {
    let mut aliases = MEM_ALIASES.lock();
    if let Err(index) = alias_index(&aliases, process_id) {
        aliases.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        aliases.insert(index, (process_id, Vec::new()));
    }
    Ok(())
}

/// Replace the alias list after the exec gate closes. The destination slot is reserved.
pub(crate) fn replace_exec_aliases(process_id: u64, snapshot: MemAliases) {
    let mut aliases = MEM_ALIASES.lock();
    if let Ok(index) = alias_index(&aliases, process_id)
        && let Some((_, ranges)) = aliases.get_mut(index)
    {
        *ranges = snapshot;
    } else {
        debug_assert!(snapshot.is_empty());
    }
}

/// A shrink cannot miss a fork being published, a new mapping between PTE
/// install and alias publication, or an unmap awaiting remote invalidation.
/// Readers do not serialize unrelated address spaces. Acquire before the
/// address-space lock and release before any provider I/O.
static BACKING_LIFECYCLE: spin::RwLock<()> = spin::RwLock::new(());

pub(crate) fn backing_lifecycle() -> spin::RwLockReadGuard<'static, ()> {
    BACKING_LIFECYCLE.read()
}

static TEST_RETIREMENT_RESERVATION_FAIL_AT: AtomicU64 = AtomicU64::new(0);
static TEST_RETIREMENT_RESERVATION_CALL: AtomicU64 = AtomicU64::new(0);
static TEST_POST_MUTATION_GUARD_ARMED: AtomicBool = AtomicBool::new(false);
static TEST_LAST_POST_MUTATION_ALLOCATIONS: AtomicU64 = AtomicU64::new(u64::MAX);

/// Selftest hook: fail the Nth individual retirement reservation before any mutation.
#[allow(dead_code)]
pub(crate) fn test_arm_retirement_reservation_failure_at(index: u64) {
    TEST_RETIREMENT_RESERVATION_CALL.store(0, Ordering::Release);
    TEST_RETIREMENT_RESERVATION_FAIL_AT.store(index, Ordering::Release);
}

/// Selftest hook: fail the next retirement preflight reservation before any mutation.
#[allow(dead_code)]
pub(crate) fn test_arm_retirement_reservation_failure() {
    test_arm_retirement_reservation_failure_at(1);
}

/// Disarm the pre-mutation reservation failure injection.
#[allow(dead_code)]
pub(crate) fn test_disarm_retirement_reservation_failure() {
    TEST_RETIREMENT_RESERVATION_FAIL_AT.store(0, Ordering::Release);
    TEST_RETIREMENT_RESERVATION_CALL.store(0, Ordering::Release);
}

fn test_retirement_reservation_failure() -> bool {
    let target = TEST_RETIREMENT_RESERVATION_FAIL_AT.load(Ordering::Acquire);
    if target == 0 {
        return false;
    }
    let call = TEST_RETIREMENT_RESERVATION_CALL
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    if call == target {
        TEST_RETIREMENT_RESERVATION_FAIL_AT.store(0, Ordering::Release);
        return true;
    }
    false
}

/// Selftest hook: count heap allocations between detachment and side-table commit.
#[allow(dead_code)]
pub(crate) fn test_arm_post_mutation_allocation_guard() {
    TEST_LAST_POST_MUTATION_ALLOCATIONS.store(u64::MAX, Ordering::Release);
    TEST_POST_MUTATION_GUARD_ARMED.store(true, Ordering::Release);
}

#[allow(dead_code)]
pub(crate) fn test_disarm_post_mutation_allocation_guard() {
    TEST_POST_MUTATION_GUARD_ARMED.store(false, Ordering::Release);
}

#[allow(dead_code)]
pub(crate) fn test_last_post_mutation_allocations() -> u64 {
    TEST_LAST_POST_MUTATION_ALLOCATIONS.load(Ordering::Acquire)
}

static RETRY_TRANSFER_PAUSE_ARMED: AtomicBool = AtomicBool::new(false);
static RETRY_TRANSFER_PAUSE_REACHED: AtomicBool = AtomicBool::new(false);
static RETRY_TRANSFER_PAUSE_RELEASE: AtomicBool = AtomicBool::new(false);

/// Selftest hook: pause the next contained-owner retry after removal from the queue.
#[allow(dead_code)]
pub(crate) fn arm_retry_transfer_pause() {
    RETRY_TRANSFER_PAUSE_REACHED.store(false, Ordering::SeqCst);
    RETRY_TRANSFER_PAUSE_RELEASE.store(false, Ordering::SeqCst);
    RETRY_TRANSFER_PAUSE_ARMED.store(true, Ordering::SeqCst);
}

/// True once the armed retry-transfer boundary was reached.
#[allow(dead_code)]
pub(crate) fn retry_transfer_pause_reached() -> bool {
    RETRY_TRANSFER_PAUSE_REACHED.load(Ordering::Acquire)
}

/// Release a paused retry-transfer boundary.
#[allow(dead_code)]
pub(crate) fn release_retry_transfer_pause() {
    RETRY_TRANSFER_PAUSE_RELEASE.store(true, Ordering::SeqCst);
}

/// Clear the retry-transfer pause after a fixture completes or aborts.
#[allow(dead_code)]
pub(crate) fn disarm_retry_transfer_pause() {
    RETRY_TRANSFER_PAUSE_ARMED.store(false, Ordering::SeqCst);
    RETRY_TRANSFER_PAUSE_RELEASE.store(true, Ordering::SeqCst);
    RETRY_TRANSFER_PAUSE_REACHED.store(false, Ordering::SeqCst);
}

fn retry_transfer_pause_point() {
    if !RETRY_TRANSFER_PAUSE_ARMED.swap(false, Ordering::AcqRel) {
        return;
    }
    RETRY_TRANSFER_PAUSE_REACHED.store(true, Ordering::Release);
    while !RETRY_TRANSFER_PAUSE_RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
}

static REVOKE_PAUSE_ARMED: AtomicBool = AtomicBool::new(false);
static REVOKE_PAUSE_REACHED: AtomicBool = AtomicBool::new(false);
static REVOKE_PAUSE_RELEASE: AtomicBool = AtomicBool::new(false);

/// Selftest hook: pause the next backing revocation after its pin check while holding the
/// backing writer lock.
#[allow(dead_code)]
pub(crate) fn arm_revoke_pause() {
    REVOKE_PAUSE_REACHED.store(false, Ordering::SeqCst);
    REVOKE_PAUSE_RELEASE.store(false, Ordering::SeqCst);
    REVOKE_PAUSE_ARMED.store(true, Ordering::SeqCst);
}

#[allow(dead_code)]
pub(crate) fn revoke_pause_reached() -> bool {
    REVOKE_PAUSE_REACHED.load(Ordering::Acquire)
}

#[allow(dead_code)]
pub(crate) fn release_revoke_pause() {
    REVOKE_PAUSE_RELEASE.store(true, Ordering::SeqCst);
}

#[allow(dead_code)]
pub(crate) fn disarm_revoke_pause() {
    REVOKE_PAUSE_ARMED.store(false, Ordering::SeqCst);
    REVOKE_PAUSE_RELEASE.store(true, Ordering::SeqCst);
    REVOKE_PAUSE_REACHED.store(false, Ordering::SeqCst);
}

fn revoke_pause_point() {
    if !REVOKE_PAUSE_ARMED.swap(false, Ordering::AcqRel) {
        return;
    }
    REVOKE_PAUSE_REACHED.store(true, Ordering::Release);
    while !REVOKE_PAUSE_RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
}

/// Record one managed-file mapping for a process.
pub fn note_mem_alias(process_id: u64, object_id: u64, start: u64, len: u64) {
    let mut aliases = MEM_ALIASES.lock();
    let index = alias_index(&aliases, process_id).unwrap_or_else(|index| {
        aliases.insert(index, (process_id, Vec::new()));
        index
    });
    let Some((_, ranges)) = aliases.get_mut(index) else {
        return;
    };
    let entry = (object_id, start, len);
    if !ranges.contains(&entry) {
        ranges.push(entry);
    }
}

/// Remove the part of a process's recorded alias ranges covered by `[start, end)`.
pub fn remove_mem_alias_range(process_id: u64, start: u64, end: u64) {
    if start >= end {
        return;
    }
    let mut aliases = MEM_ALIASES.lock();
    let Ok(index) = alias_index(&aliases, process_id) else {
        return;
    };
    let Some((_, ranges)) = aliases.get_mut(index) else {
        return;
    };
    let splits = ranges
        .iter()
        .filter(|(_, range_start, len)| {
            let range_end = range_start.saturating_add(*len);
            *range_start < start && range_end > end
        })
        .count();
    if splits > 0 && ranges.try_reserve(splits).is_err() {
        return;
    }
    let mut index = 0usize;
    while let Some(&(object_id, range_start, len)) = ranges.get(index) {
        let range_end = range_start.saturating_add(len);
        if range_end <= start || range_start >= end {
            index = index.saturating_add(1);
            continue;
        }
        if range_start < start && range_end > end {
            if let Some(slot) = ranges.get_mut(index) {
                *slot = (object_id, range_start, start.saturating_sub(range_start));
            }
            let next = index.saturating_add(1);
            ranges.insert(next, (object_id, end, range_end.saturating_sub(end)));
            index = next.saturating_add(1);
        } else if range_start < start {
            if let Some(slot) = ranges.get_mut(index) {
                *slot = (object_id, range_start, start.saturating_sub(range_start));
            }
            index = index.saturating_add(1);
        } else if range_end > end {
            if let Some(slot) = ranges.get_mut(index) {
                *slot = (object_id, end, range_end.saturating_sub(end));
            }
            index = index.saturating_add(1);
        } else {
            ranges.swap_remove(index);
        }
    }
}

/// Publish the alias ranges derived from the child's cloned object table.
pub fn publish_mem_aliases(process_id: u64, snapshot: MemAliases) -> Result<(), Errno> {
    if !snapshot.is_empty() {
        reserve_exec_aliases(process_id)?;
        replace_exec_aliases(process_id, snapshot);
    }
    Ok(())
}

/// Drop a process's alias ranges after exit.
pub fn forget_mem_aliases(process_id: u64) {
    let mut aliases = MEM_ALIASES.lock();
    if let Ok(index) = alias_index(&aliases, process_id) {
        aliases.remove(index);
    }
}

/// Number of alias ranges recorded for a process (diagnostic).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub fn mem_alias_count(process_id: u64) -> usize {
    let aliases = MEM_ALIASES.lock();
    alias_index(&aliases, process_id)
        .ok()
        .and_then(|index| aliases.get(index))
        .map_or(0, |(_, ranges)| ranges.len())
}

/// Check the alias index at the file-replacement qtest's unmap commit boundary.
pub(crate) fn check_file_unmap_aliases(process_id: u64, start: u64, end: u64) {
    let aliases = MEM_ALIASES.lock();
    let remaining = alias_index(&aliases, process_id)
        .ok()
        .and_then(|index| aliases.get(index))
        .is_some_and(|(_, ranges)| {
            ranges
                .iter()
                .any(|&(_, base, len)| base < end && start < base.saturating_add(len))
        });
    drop(aliases);
    if remaining {
        crate::log::marker_line(format_args!(
            "mmap-rights: fail alias present after unmap commit"
        ));
    } else {
        crate::log::marker_line(format_args!("mmap-rights: unmap aliases committed ok"));
    }
}

/// True when `process_id` published a mapping of `object_id`.
fn has_mem_alias(process_id: u64, object_id: u64) -> bool {
    let aliases = MEM_ALIASES.lock();
    alias_index(&aliases, process_id)
        .ok()
        .and_then(|index| aliases.get(index))
        .is_some_and(|(_, ranges)| ranges.iter().any(|(id, _, _)| *id == object_id))
}

/// One writable pager alias made read-only while its cross-CPU invalidation is unconfirmed.
///
/// The entry lives in the owning address space until a successful flush covers it; a confirmed
/// entry drops the pager's alias count. An entry that is still here keeps its page dirty, so a
/// stale writable translation cannot be certified clean.
struct PagerRevocation {
    id: u64,
    object: Arc<MemObject>,
    page: u64,
    address: u64,
}

/// The outstanding pager write revocations of one address space.
///
/// Kept outside [`UserAddressSpace`] so the `Process` value stays inside its syscall-entry stack
/// budget; the page-table root identifies the owner for the lifetime of the address space.
struct PagerRevocations {
    root: u64,
    entries: Vec<PagerRevocation>,
}

static PAGER_REVOCATIONS: Mutex<Vec<PagerRevocations>> = Mutex::new(Vec::new());
static NEXT_REVOCATION: AtomicU64 = AtomicU64::new(1);

fn record_pager_revocations(
    root: u64,
    revoked: Vec<(u64, Arc<MemObject>, u64)>,
    covered: &mut Vec<(u64, u64)>,
) {
    if revoked.is_empty() {
        return;
    }
    let mut table = PAGER_REVOCATIONS.lock();
    let slot = table
        .iter()
        .position(|item| item.root == root)
        .unwrap_or_else(|| {
            let index = table.len();
            table.push(PagerRevocations {
                root,
                entries: Vec::new(),
            });
            index
        });
    let Some(pending) = table.get_mut(slot) else {
        return;
    };
    for (address, object, page) in revoked {
        // A late flush can outlive an empty queue or even the old root.
        let id = NEXT_REVOCATION.fetch_add(1, Ordering::Relaxed);
        pending.entries.push(PagerRevocation {
            id,
            object,
            page,
            address,
        });
        covered.push((id, address));
    }
}

/// Dirty or writing pager pages that must be written back, the virtual range whose revoked write
/// access needs a TLB flush, and the revocations that this flush covers (`(id, address)`).
type PagerWriteback = (
    Vec<(Arc<MemObject>, u64)>,
    Option<(u64, u64)>,
    Vec<(u64, u64)>,
);

/// Pages one bounded writeback batch may contain.
///
/// FreeBSD `vm_object_page_clean_flush` walks a resident-page cluster bounded by
/// `BLIST_MAX_ALLOC` (`sys/sys/blist.h`: `sizeof(u_daddr_t) * 8`, 64 on 64-bit); the batch is the
/// unit that owns one dirty-generation observation. Raven keeps the bound even though its pager
/// wire contract carries one page per `PageOut` packet.
pub(crate) const PAGER_CLEAN_BATCH: usize = 64;

/// The token `process::handle_page_fault` consumes after releasing the address-space lock.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub struct PagerFault {
    /// The pager-backed object; the mapping or the provider keeps it alive across the wait.
    pub object: Weak<MemObject>,
    /// Page index inside the object.
    pub page: u64,
    /// Faulting user address.
    pub cr2: u64,
    /// The faulting access was a write (`ESR_EL1.ISS.WnR`/x86 W bit).
    pub write: bool,
    /// Address-space identity captured at fault preparation.
    pub space: u64,
    /// Mapping identity captured at fault preparation.
    pub mapping: u64,
    /// Access captured at fault preparation.
    pub access: raven_pager::FaultAccess,
    /// Maximum forward pages within this live mapping and VMA.
    pub forward: u8,
}

/// One device-window mapping: the physical pages belong to hardware and are never freed.
#[derive(Clone, Copy)]
struct MmioMapping {
    start: u64,
    len: u64,
}

impl MmioMapping {
    fn contains(&self, address: u64) -> bool {
        address >= self.start && address < self.start.saturating_add(self.len)
    }
}

/// One DMA-buffer mapping: the frames are owned by the buffer object, which the mapping keeps
/// alive until it is unmapped.
struct DmaMapping {
    start: u64,
    len: u64,
    offset: u64,
    buffer: alloc::sync::Arc<crate::driver::DmaBuffer>,
}

impl DmaMapping {
    fn contains(&self, address: u64) -> bool {
        address >= self.start && address < self.start.saturating_add(self.len)
    }
}

/// Reserved virtual window for kernel-owned IPC capture buffers.
///
/// The range is inserted as a zero-protection VMA in every user address space, so the normal
/// `MAP` allocator never hands it out and `UNMAP`/`PROTECT` reject it. The kernel maps its own
/// frames into individual slots on demand; those frames are not owned by the address space.
pub mod capture_window {
    /// First address of the window.
    pub const BASE: u64 = 0x0000_6000_0000_0000;
    /// Size of one capture slot (the largest capture is `MAX_TRANSFER`).
    pub const SLOT_SIZE: u64 = 4 * 1024 * 1024;
    /// Number of concurrent captures per server process.
    pub const SLOTS: usize = 8;
    /// Total reserved size.
    pub const SIZE: u64 = SLOT_SIZE * SLOTS as u64;

    const _: () = {
        assert!(BASE + SIZE <= super::USER_END);
        assert!(SLOT_SIZE.is_multiple_of(super::PAGE_SIZE));
    };
}

/// A user address space: page tables, VMAs and memory-object ownership.
pub struct UserAddressSpace {
    aspace: core::mem::ManuallyDrop<AddressSpace>,
    /// Identity of this address space (never reused while any token may exist).
    space_id: u32,
    vmas: Vmas,
    objects: Vec<ObjectMapping>,
    mmio: Vec<MmioMapping>,
    dma: Vec<DmaMapping>,
    /// Per-range fork inheritance flags and the handle the mapping came from.
    inherit: Vec<InheritRange>,
    /// Bumped on every mapping change.
    mapping_generation: u32,
    /// Randomized first anonymous mmap hint for this process image.
    mmap_base: u64,
    /// Randomized initial stack VMA base for this process image.
    stack_base: u64,
}

/// Stable owner identity and retained mapping pins captured for a robust-list walk.
///
/// A robust-list walk keeps this snapshot together with a root borrow so owner destruction can
/// remove the process's address-space slot without losing the mapping pins or root identity.
/// Per-word mapping resolution uses the live address space while attached and the detached-root
/// identity table published by destruction while detached.
pub(crate) struct FutexIdentitySnapshot {
    process_id: u64,
    root: u64,
    incarnation: RootIncarnation,
    objects: Vec<ObjectMapping>,
}

impl Drop for FutexIdentitySnapshot {
    fn drop(&mut self) {
        mapping_pin::release_all(
            self.objects
                .iter()
                .map(|mapping| mapping.object.borrowed_mapping_pin()),
        );
    }
}

impl FutexIdentitySnapshot {
    pub(crate) fn process_id(&self) -> u64 {
        self.process_id
    }

    pub(crate) fn root(&self) -> u64 {
        self.root
    }

    pub(crate) fn incarnation(&self) -> RootIncarnation {
        self.incarnation
    }
}

/// Mapping-identity pin held through a robust word write and its waiter wake.
pub(crate) struct FutexKeyPin {
    key: Option<(u64, u64)>,
    object: Option<Arc<MemObject>>,
    pinned: bool,
}

impl FutexKeyPin {
    /// Resolved wait-queue key, or `None` when the address is not a current VMA (the actual
    /// usercopy still reports the fault).
    pub(crate) fn key(&self) -> Option<(u64, u64)> {
        self.key
    }
}

impl Drop for FutexKeyPin {
    fn drop(&mut self) {
        if let Some(object) = self.object.take()
            && self.pinned
        {
            object.remove_borrowed_mapping();
        }
    }
}

/// One mapping identity retained for a detached root while admitted borrowers finish.
struct DetachedFutexMapping {
    start: u64,
    len: u64,
    offset: u64,
    shared: bool,
    object: Weak<MemObject>,
}

impl DetachedFutexMapping {
    fn contains(&self, address: u64) -> bool {
        address >= self.start && address < self.start.saturating_add(self.len)
    }
}

/// Actual mapping tree of a root detached from its process slot for deferred destruction.
///
/// The destruction owner publishes this before retirement admission so a robust walk using the
/// borrowed root resolves the actual B mapping rather than its stale initial snapshot.
struct DetachedFutexIdentity {
    root: u64,
    incarnation: RootIncarnation,
    vmas: Vec<Vma>,
    mappings: Vec<DetachedFutexMapping>,
}

static DETACHED_FUTEX_IDENTITIES: Mutex<Vec<DetachedFutexIdentity>> = Mutex::new(Vec::new());

fn remove_detached_futex_identity(incarnation: RootIncarnation) {
    DETACHED_FUTEX_IDENTITIES
        .lock()
        .retain(|entry| entry.incarnation != incarnation);
}

/// Backing object ids retained by a failed ordinary destruction owner.
struct ContainedBackingEntry {
    root: u64,
    incarnation: RootIncarnation,
    object_ids: Vec<u64>,
}

/// Independent of the quarantine queue so protection survives owner removal for retry.
static CONTAINED_BACKINGS: Mutex<Vec<ContainedBackingEntry>> = Mutex::new(Vec::new());

/// True while a contained destruction owner still retains `object_id`.
pub(crate) fn is_contained_backing_id(object_id: u64) -> bool {
    CONTAINED_BACKINGS
        .lock()
        .iter()
        .any(|entry| entry.object_ids.contains(&object_id))
}

fn clear_containment_protection(incarnation: RootIncarnation) {
    CONTAINED_BACKINGS
        .lock()
        .retain(|entry| entry.incarnation != incarnation);
}

/// One mapping-bound word operation: the read, owner-death update and wake key all refer to the
/// same mapping identity and, for a committed write, the same physical leaf.
pub(crate) struct FutexWordBinding {
    key_pin: FutexKeyPin,
    root: u64,
    incarnation: RootIncarnation,
    detached: bool,
    generation: u32,
    process_id: u64,
    physical: Option<u64>,
    writable: bool,
}

impl FutexWordBinding {
    pub(crate) fn key(&self) -> Option<(u64, u64)> {
        self.key_pin.key()
    }

    pub(crate) fn is_detached(&self) -> bool {
        self.detached
    }
}

/// Outcome of committing one owner-death word to a bound mapping.
pub(crate) enum FutexWordCommit {
    Written,
    Changed,
}

fn translate_futex_word(
    result: Option<(PhysAddr, PageFlags, PageSize)>,
    address: u64,
) -> (Option<u64>, bool) {
    let Some((physical, flags, size)) = result else {
        return (None, false);
    };
    if !flags.is_present() || !flags.is_user() {
        return (None, false);
    }
    let mask = size.bytes().saturating_sub(1);
    let offset = address & mask;
    let physical = physical.0.checked_add(offset);
    (physical, flags.is_writable())
}

fn translate_root_futex_word(root: u64, address: u64) -> (Option<u64>, bool) {
    translate_futex_word(
        crate::memory::paging::translate_user_root_leaf(root, address),
        address,
    )
}

fn write_physical_word(physical: u64, value: u32) -> Result<(), Errno> {
    let pointer = frame::phys_to_virt(frame::PhysAddr(physical));
    if pointer.is_null() {
        return Err(Errno::EFAULT);
    }
    let bytes = value.to_ne_bytes();
    // SAFETY: the physical address was resolved from the bound user leaf and remains owned by
    // either the pinned object, the frozen detached root, or the address-space lock held by the
    // committing caller; writing four bytes stays inside that frame.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
    }
    core::sync::atomic::fence(Ordering::Release);
    Ok(())
}

/// Resolve and pin the actual mapping of a detached root at `address`.
///
/// Caller holds backing read exclusion. The root remains borrowed and frozen while destruction
/// waits for the borrower to finish, so the published mapping table is stable for the access.
pub(crate) fn bind_detached_futex_word(
    root: u64,
    incarnation: RootIncarnation,
    address: u64,
    process_id: u64,
) -> Result<Option<FutexWordBinding>, Errno> {
    let table = DETACHED_FUTEX_IDENTITIES.lock();
    let Some(identity) = table
        .iter()
        .find(|identity| identity.root == root && identity.incarnation == incarnation)
    else {
        return Ok(None);
    };
    let in_vma = identity.vmas.iter().any(|vma| vma.contains(address));
    let mapping = identity
        .mappings
        .iter()
        .find(|mapping| mapping.contains(address));
    let mut pinned_object = None;
    let key = if !in_vma {
        None
    } else if let Some(mapping) = mapping {
        let Some(object) = mapping.object.upgrade() else {
            return Err(Errno::EFAULT);
        };
        let key = if mapping.shared {
            let offset = address
                .checked_sub(mapping.start)
                .and_then(|delta| mapping.offset.checked_add(delta));
            offset.map(|offset| crate::syscall::futex::shared_futex_key(object.id(), offset))
        } else {
            Some((process_id, address))
        };
        if !object.try_add_borrowed_mapping() {
            return Err(Errno::ENOMEM);
        }
        pinned_object = Some(object);
        key
    } else {
        Some((process_id, address))
    };
    let key_pin = FutexKeyPin {
        key,
        pinned: pinned_object.is_some(),
        object: pinned_object,
    };
    let identity_root = identity.root;
    let identity_incarnation = identity.incarnation;
    drop(table);
    let (physical, writable) = translate_root_futex_word(identity_root, address);
    Ok(Some(FutexWordBinding {
        key_pin,
        root: identity_root,
        incarnation: identity_incarnation,
        detached: true,
        generation: 0,
        process_id,
        physical,
        writable,
    }))
}

/// Commit an owner-death word to a detached-root binding whose page tables are frozen until the
/// borrower drains.
pub(crate) fn commit_detached_futex_word(
    binding: &FutexWordBinding,
    _address: u64,
    value: u32,
) -> Result<(), Errno> {
    if !binding.detached || binding.physical.is_none() || !binding.writable {
        return Err(Errno::EFAULT);
    }
    let Some(physical) = binding.physical else {
        return Err(Errno::EFAULT);
    };
    write_physical_word(physical, value)
}

/// Deferred TLB shootdown and frame recycling after an `unmap`.
///
/// `UserAddressSpace::unmap` runs under the caller's address-space mutex. It must not wait for a
/// remote TLB acknowledgement there: a peer blocked on that mutex would never reach its SGI
/// handler. The caller drops the mutex and then calls [`UnmapDeferred::finish`].
pub struct UnmapDeferred {
    frames: Option<Vec<u64>>,
    // A foreign frame belongs to the object. Its grant must also exclude
    // conflicting opens until the last CPU has discarded the old translation.
    mappings: Option<Vec<ObjectMapping>>,
    writes: Option<DeferredWrites>,
    /// Sealed removal owner bound before the first detachment. It retains the root lease and
    /// drives its own architectural completion; dropping it unresolved quarantines the tables.
    pending_tables: Option<table_retire::PendingTableRetirement>,
}

/// Group consecutive writable leaves so that revoking a dense shared mapping
/// needs one record. Keep the pager's alias counters live through shootdown.
#[derive(Default)]
struct DeferredWrites(Vec<(Arc<MemObject>, u64, u64)>);

impl DeferredWrites {
    fn record(&mut self, mappings: &[ObjectMapping], addr: u64) -> Result<(), Errno> {
        let index = mappings.partition_point(|m| m.start.saturating_add(m.len) <= addr);
        let Some(mapping) = mappings
            .get(index)
            .filter(|m| m.contains(addr) && m.shared && m.object.is_paged())
        else {
            return Ok(());
        };
        let page = mapping
            .offset
            .checked_add(addr.saturating_sub(mapping.start))
            .ok_or(Errno::EINVAL)?
            / PAGE_SIZE;
        if let Some((object, _, end)) = self.0.last_mut()
            && Arc::ptr_eq(object, &mapping.object)
            && *end == page
        {
            *end = end.saturating_add(1);
            return Ok(());
        }
        self.0.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        self.0
            .push((Arc::clone(&mapping.object), page, page.saturating_add(1)));
        Ok(())
    }

    fn confirm(self) {
        for (object, start, end) in self.0 {
            for page in start..end {
                object.writable_alias_unmapped(page);
            }
        }
    }
}

/// Frames whose cross-CPU revocation was never confirmed.
///
/// A failed completion means the local or remote TLB may still translate the range, so data and
/// page-table frames stay owned by the fail-stop quarantine ledger (see
/// [`crate::memory::table_retire`]); this is a deliberate permanent retention, not a retry
/// counter. No policy can prove the stale entry is gone without a successful invalidation of the
/// same range.
/// Monotonic address-space identity.
static NEXT_SPACE_ID: AtomicU32 = AtomicU32::new(1);
static NEXT_MAPPING_ID: AtomicU64 = AtomicU64::new(1);

fn next_space_id() -> u32 {
    NEXT_SPACE_ID.fetch_add(1, Ordering::Relaxed)
}

fn next_mapping_id() -> u64 {
    NEXT_MAPPING_ID.fetch_add(1, Ordering::Relaxed)
}

/// Record a parent write-protection range for the post-fork TLB shootdown, coalescing adjacent
/// pages. Accumulating before the call is required: the caller must drop both address-space
/// locks before waiting for remote acknowledgements.
fn record_parent_flush(ranges: &mut Vec<(u64, u64)>, start: u64, len: u64) {
    if let Some(last) = ranges.last_mut()
        && last.0.saturating_add(last.1) == start
    {
        last.1 = last.1.saturating_add(len);
        return;
    }
    ranges.push((start, len));
}

/// Number of data frames retained because a revocation was unconfirmed.
pub fn quarantined_frames() -> u64 {
    table_retire::quarantined_frames()
}

/// Number of page-table frames retained because completion was unconfirmed.
pub fn quarantined_tables() -> u64 {
    table_retire::quarantined_tables()
}

/// Number of unmaps that ended in quarantine.
pub fn quarantined_ranges() -> u64 {
    table_retire::quarantined_ranges()
}

/// Number of address-space roots retained because no quiescence proof existed.
pub fn quarantined_roots() -> u64 {
    table_retire::quarantined_roots()
}

impl UnmapDeferred {
    /// Flush every remote TLB, then recycle the frames that were owned by the mapping.
    ///
    /// Returns false when the invalidation was not confirmed; the frames are then quarantined
    /// rather than recycled under a possibly stale translation, and the caller must report the
    /// failure. Release happens only after the acknowledgement of the exact target set whose TLB
    /// could hold the range.
    pub fn finish(self) -> bool {
        self.finish_holding_mappings().0
    }

    /// Keep grants, including the shared-writer exclusion, until the caller
    /// has finished writing back dirty pages outside the address-space lock.
    pub(crate) fn finish_holding_mappings(mut self) -> (bool, Vec<ObjectMapping>) {
        let Some(pending_tables) = self.pending_tables.take() else {
            return (false, Vec::new());
        };
        let frames = self.frames.take().unwrap_or_default();
        let mappings = self.mappings.take().unwrap_or_default();
        let writes = self.writes.take().unwrap_or_default();
        match pending_tables.complete() {
            table_retire::TableCompletion::Released(confirmed) => {
                writes.confirm();
                for physical in frames {
                    let physical = frame::PhysAddr(physical);
                    if table_retire::frame_retained_by_quarantine(physical) {
                        continue;
                    }
                    if frame::is_shared(physical) {
                        frame::release_shared(physical);
                    } else if !frame::defer_pinned_free(physical.0) {
                        let _ = frame::free_frame(physical);
                    }
                }
                let _ = confirmed.release();
                (true, mappings)
            }
            table_retire::TableCompletion::Failed(quarantined) => {
                table_retire::quarantine_unmap(frames, mappings, quarantined);
                (false, Vec::new())
            }
        }
    }

    /// Flush the replaced range without recycling the data frames.
    ///
    /// A failed `FILE_REPLACE` puts the saved leaves back, so the data frames in this completion
    /// are live again. Only the invalidation is required for them; releasing them would free the
    /// private copy-on-write pages the restore just remapped. Detached intermediate tables are no
    /// longer reachable from the restored tree, so they follow the completion disposition: release
    /// after confirmation, quarantine on failure.
    pub fn flush_without_release(mut self) -> bool {
        let Some(pending_tables) = self.pending_tables.take() else {
            return false;
        };
        let _frames = self.frames.take();
        let _mappings = self.mappings.take();
        let _writes = self.writes.take();
        match pending_tables.complete() {
            table_retire::TableCompletion::Released(confirmed) => {
                let _ = confirmed.release();
                true
            }
            table_retire::TableCompletion::Failed(quarantined) => {
                drop(quarantined);
                false
            }
        }
    }
}

impl Drop for UnmapDeferred {
    fn drop(&mut self) {
        if self.pending_tables.is_none()
            && self.frames.is_none()
            && self.mappings.is_none()
            && self.writes.is_none()
        {
            return;
        }
        let tables = self
            .pending_tables
            .take()
            .map(table_retire::PendingTableRetirement::abandon)
            .unwrap_or_else(table_retire::QuarantinedTables::empty);
        let frames = self.frames.take().unwrap_or_default();
        let mappings = self.mappings.take().unwrap_or_default();
        self.writes.take();
        table_retire::quarantine_unmap(frames, mappings, tables);
    }
}

/// Deferred TLB shootdown after a `protect` under the address-space mutex.
pub struct ProtectDeferred {
    start: u64,
    len: u64,
    root: u64,
    covered: Vec<(u64, u64)>,
    /// Root lifetime lease retained through the deferred completion.
    _lease: RootLease<'static>,
}

impl ProtectDeferred {
    /// Flush the range after the caller releases the address-space mutex.
    ///
    /// Returns the public result for the architecture completion. The page tables and the VMA
    /// tree already hold the new protection; a failed completion is reported, not hidden and not
    /// rolled back, because undoing it would need a second shootdown that can fail the same way.
    pub fn finish(self) -> Result<(), Errno> {
        let completed =
            crate::sched::smp::shootdown::flush_range_for_root(self.root, self.start, self.len);
        if completed {
            UserAddressSpace::confirm_revocations(self.root, &self.covered);
        }
        crate::memory::protect_complete::protect_result(completed)
    }
}

/// A normal fault error can be returned from code that still speaks `Errno`.
impl From<Errno> for FaultError {
    fn from(error: Errno) -> Self {
        FaultError::Errno(error)
    }
}

/// True when the S928 frame-identity hold diagnostics are enabled.
///
/// The first call parses the command line once; every later hold path pays one cached atomic
/// load, so the diagnostic never adds a command-line scan to pin or share transitions.
pub(crate) fn trace_s928() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s928-pincheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Pages per initfs mapping batch. Mirrors the heap batch so a bounded transaction installs and
/// publishes contiguous fresh leaves without one invalidation sequence per page.
const INITFS_BATCH_PAGES: usize = 64;

/// Pages per anonymous mapping batch. Matches the heap and initfs bound so one allocator lock
/// window and one leaf publication cover at most 64 fresh pages (FreeBSD `pmap_qenter` batching;
/// NetBSD `uvm_pagealloc` batching).
const ANON_BATCH_PAGES: usize = 64;

impl UserAddressSpace {
    /// Capture the owner identity and retain mapping pins for the duration of a robust walk.
    pub(crate) fn futex_identity_snapshot(&self, process_id: u64) -> Option<FutexIdentitySnapshot> {
        let mut objects = Vec::new();
        objects.try_reserve_exact(self.objects.len()).ok()?;
        for mapping in &self.objects {
            objects.push(mapping.clone());
        }
        if !mapping_pin::try_acquire_all(
            objects
                .iter()
                .map(|mapping| mapping.object.borrowed_mapping_pin()),
        ) {
            return None;
        }
        Some(FutexIdentitySnapshot {
            process_id,
            root: self.root().0,
            incarnation: self.root_incarnation(),
            objects,
        })
    }

    /// Resolve the current wait-queue key for `address` and pin any owning object mapping.
    ///
    /// A non-VMA address leaves the key unresolved so the subsequent usercopy returns its
    /// normal fault; saturation refuses the operation before any access or wake.
    pub(crate) fn pin_futex_key(
        &self,
        address: u64,
        process_id: u64,
    ) -> Result<FutexKeyPin, Errno> {
        let key = match self.shared_futex_key(address) {
            Ok(Some((object, offset))) => {
                Some(crate::syscall::futex::shared_futex_key(object, offset))
            }
            Ok(None) => Some((process_id, address)),
            Err(_) => None,
        };
        let Some(mapping) = self
            .objects
            .iter()
            .find(|mapping| mapping.contains(address))
        else {
            return Ok(FutexKeyPin {
                key,
                object: None,
                pinned: false,
            });
        };
        if !mapping.object.try_add_borrowed_mapping() {
            return Err(Errno::ENOMEM);
        }
        Ok(FutexKeyPin {
            key,
            object: Some(Arc::clone(&mapping.object)),
            pinned: true,
        })
    }

    fn translate_futex_word(&mut self, address: u64) -> (Option<u64>, bool) {
        let Some(virt) = VirtAddr::new(address) else {
            return (None, false);
        };
        let result = self
            .aspace
            .mapper()
            .ok()
            .and_then(|mut mapper| mapper.translate(virt));
        translate_futex_word(result, address)
    }

    /// Bind one user word to the current mapping identity and physical leaf in this space.
    pub(crate) fn bind_futex_word(
        &mut self,
        address: u64,
        process_id: u64,
    ) -> Result<FutexWordBinding, Errno> {
        let key_pin = self.pin_futex_key(address, process_id)?;
        let generation = self.mapping_generation;
        let (physical, writable) = self.translate_futex_word(address);
        Ok(FutexWordBinding {
            key_pin,
            root: self.root().0,
            incarnation: self.root_incarnation(),
            detached: false,
            generation,
            process_id,
            physical,
            writable,
        })
    }

    /// Commit an owner-death word only if the bound mapping is still the current mapping.
    pub(crate) fn commit_futex_word(
        &mut self,
        binding: &FutexWordBinding,
        address: u64,
        value: u32,
    ) -> Result<FutexWordCommit, Errno> {
        if binding.detached
            || binding.root != self.root().0
            || binding.incarnation != self.root_incarnation()
            || binding.generation != self.mapping_generation
        {
            return Ok(FutexWordCommit::Changed);
        }
        let current_key = match self.shared_futex_key(address) {
            Ok(Some((object, offset))) => {
                Some(crate::syscall::futex::shared_futex_key(object, offset))
            }
            Ok(None) => Some((binding.process_id, address)),
            Err(_) => None,
        };
        if current_key != binding.key() {
            return Ok(FutexWordCommit::Changed);
        }
        let (physical, writable) = self.translate_futex_word(address);
        if physical != binding.physical {
            return Ok(FutexWordCommit::Changed);
        }
        let Some(physical) = physical else {
            return Err(Errno::EFAULT);
        };
        if !writable {
            return Err(Errno::EFAULT);
        }
        write_physical_word(physical, value)?;
        Ok(FutexWordCommit::Written)
    }

    /// Publish the actual detached mapping tree for a root entering destruction.
    fn publish_detached_futex_identity(&self) -> bool {
        let count = self.vmas.iter().count();
        let mut vmas = Vec::new();
        if vmas.try_reserve_exact(count).is_err() {
            return false;
        }
        vmas.extend(self.vmas.iter());
        let mut mappings = Vec::new();
        if mappings.try_reserve_exact(self.objects.len()).is_err() {
            return false;
        }
        for mapping in &self.objects {
            mappings.push(DetachedFutexMapping {
                start: mapping.start,
                len: mapping.len,
                offset: mapping.offset,
                shared: mapping.shared,
                object: Arc::downgrade(&mapping.object),
            });
        }
        let identity = DetachedFutexIdentity {
            root: self.aspace.root().0,
            incarnation: self.aspace.root_incarnation(),
            vmas,
            mappings,
        };
        let mut table = DETACHED_FUTEX_IDENTITIES.lock();
        table.retain(|entry| entry.incarnation != identity.incarnation);
        if table.try_reserve(1).is_err() {
            return false;
        }
        table.push(identity);
        true
    }

    /// Continuously protect every retained object mapping from backing revocation/truncation.
    /// Caller holds backing read exclusion so a concurrent revoke sees either the ledger entry
    /// or the acquired mapping pins with no gap during ownership transfer.
    fn ensure_containment_protection(&self) {
        let root = self.aspace.root().0;
        let incarnation = self.aspace.root_incarnation();
        if CONTAINED_BACKINGS
            .lock()
            .iter()
            .any(|entry| entry.root == root && entry.incarnation == incarnation)
        {
            return;
        }
        let mut object_ids = Vec::new();
        if object_ids.try_reserve_exact(self.objects.len()).is_err() {
            crate::arch::halt();
        }
        for mapping in &self.objects {
            let id = mapping.object.id();
            if !object_ids.contains(&id) {
                object_ids.push(id);
            }
        }
        let mut table = CONTAINED_BACKINGS.lock();
        if table
            .iter()
            .any(|entry| entry.root == root && entry.incarnation == incarnation)
        {
            return;
        }
        if table.try_reserve(1).is_err() {
            drop(table);
            crate::arch::halt();
        }
        table.push(ContainedBackingEntry {
            root,
            incarnation,
            object_ids,
        });
    }

    /// Alias ranges represented by this address space's live object mappings.
    pub(crate) fn alias_snapshot(&self) -> Result<MemAliases, Errno> {
        let mut aliases = Vec::new();
        aliases
            .try_reserve_exact(self.objects.len())
            .map_err(|_| Errno::ENOMEM)?;
        aliases.extend(
            self.objects
                .iter()
                .map(|mapping| (mapping.object.id(), mapping.start, mapping.len)),
        );
        Ok(aliases)
    }

    /// Wrap a fresh page-table root with an empty VMA tree.
    pub fn new(aspace: AddressSpace) -> Self {
        Self::try_new(aspace).expect("initial capture window")
    }

    /// A recoverable replacement must be able to abandon even the first VMA.
    pub(crate) fn try_new(aspace: AddressSpace) -> Result<Self, Errno> {
        let mut vmas = Vmas::new(USER_MIN..USER_END);
        vmas.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        // The window is a compile-time constant inside `USER_MIN..USER_END` and the tree is
        // empty, so the insert cannot fail; keeping the VMA makes `MAP` skip and `UNMAP`/
        // `PROTECT` reject the range.
        let _ = vmas.insert(
            capture_window::BASE,
            capture_window::SIZE,
            0,
            Backing::Anonymous,
        );
        Ok(Self {
            aspace: core::mem::ManuallyDrop::new(aspace),
            space_id: next_space_id(),
            vmas,
            objects: Vec::new(),
            mmio: Vec::new(),
            dma: Vec::new(),
            inherit: Vec::new(),
            mapping_generation: 0,
            mmap_base: aslr::mmap_base(),
            stack_base: aslr::stack_base(),
        })
    }

    /// Randomized anonymous-mmap hint for this process image.
    #[must_use]
    pub const fn mmap_base(&self) -> u64 {
        self.mmap_base
    }

    /// Randomized initial stack VMA base for this process image.
    #[must_use]
    pub const fn stack_base(&self) -> u64 {
        self.stack_base
    }

    /// Monotonic mapping generation, bumped by every map/unmap/protect.
    pub fn generation(&self) -> u64 {
        u64::from(self.mapping_generation)
    }

    fn bump_generation(&mut self) {
        self.mapping_generation = self.mapping_generation.wrapping_add(1);
    }

    /// Address-space root for the scheduler.
    pub fn root(&self) -> PhysAddr {
        self.aspace.root()
    }

    /// Registered lifetime incarnation of this address space's root.
    pub fn root_incarnation(&self) -> RootIncarnation {
        self.aspace.root_incarnation()
    }

    /// The live address-space root owner used by capture mapping retirement.
    pub(crate) fn aspace_mut(&mut self) -> &mut AddressSpace {
        &mut self.aspace
    }

    /// A mapper over this address space's root.
    pub fn mapper(&mut self) -> Result<AddressSpaceMapper<'_>, MapError> {
        self.aspace.mapper()
    }

    /// Inspect logical access and the leaf translation under the same address-space lock.
    pub(crate) fn user_mappings(
        &mut self,
    ) -> Result<(&Vmas, &[ObjectMapping], AddressSpaceMapper<'_>), MapError> {
        Ok((&self.vmas, &self.objects, self.aspace.mapper()?))
    }

    pub(crate) fn has_shared_mapping(&self, start: u64, end: u64) -> bool {
        let first = self
            .objects
            .partition_point(|m| m.start.saturating_add(m.len) <= start);
        self.objects
            .iter()
            .skip(first)
            .take_while(|m| m.start < end)
            .any(|m| m.shared)
    }

    /// Read-only VMA view.
    pub fn vmas(&self) -> &Vmas {
        &self.vmas
    }

    /// Mutable VMA view.
    pub fn vmas_mut(&mut self) -> &mut Vmas {
        &mut self.vmas
    }

    #[allow(dead_code)]
    pub(crate) fn test_seed_mmio_span(&mut self, start: u64, len: u64) {
        self.mmio.push(MmioMapping { start, len });
    }

    #[allow(dead_code)]
    pub(crate) fn test_seed_dma_span(&mut self, start: u64, len: u64) {
        self.dma.push(DmaMapping {
            start,
            len,
            offset: 0,
            buffer: crate::driver::DmaBuffer::test_empty(),
        });
    }

    #[allow(dead_code)]
    pub(crate) fn test_side_table_lengths(&self) -> (usize, usize, usize, usize) {
        (
            self.objects.len(),
            self.inherit.len(),
            self.mmio.len(),
            self.dma.len(),
        )
    }

    /// Backing `MemObject` id and byte offset for `address`, if a memory-object mapping covers it.
    ///
    /// The executable-image authority uses this to prove that a VMA belongs to the object the
    /// caller presented; `None` covers anonymous, initfs, MMIO and DMA mappings, which are not
    /// attributable to a caller-supplied image object.
    pub fn object_at(&self, address: u64) -> Option<(u64, u64)> {
        self.objects.iter().find_map(|mapping| {
            let end = mapping.start.checked_add(mapping.len)?;
            if address < mapping.start || address >= end {
                return None;
            }
            Some((
                mapping.object.id(),
                mapping
                    .offset
                    .saturating_add(address.saturating_sub(mapping.start)),
            ))
        })
    }

    /// True when this address space retains a live object mapping for `object_id`.
    pub(crate) fn has_object_mapping(&self, object_id: u64) -> bool {
        self.objects
            .iter()
            .any(|mapping| mapping.object.id() == object_id)
    }

    /// True when every page of `start..start + len` is a `PROT_NONE` reservation.
    ///
    /// `map::REPLACE` may only overwrite such reservations (CR-24); a range with a hole or any
    /// page carrying a real protection is not replaceable.
    pub fn is_reservation(&self, start: u64, len: u64) -> bool {
        if len == 0
            || !start.is_multiple_of(PAGE_SIZE)
            || !len.is_multiple_of(PAGE_SIZE)
            || !self.vmas.is_fully_mapped(start, len)
        {
            return false;
        }
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        // Only anonymous reservations are replaceable. A file-backed or pager-backed mapping
        // carries dirty pages that the replace path does not page out under the lock.
        if self
            .objects
            .iter()
            .any(|mapping| mapping.start < end && start < mapping.start.saturating_add(mapping.len))
        {
            return false;
        }
        let mut page = start;
        while page < end {
            let Some(vma) = self.vmas.find(page) else {
                return false;
            };
            if vma.prot() != 0 || vma.backing() != Backing::Anonymous {
                return false;
            }
            let Some(next) = page.checked_add(PAGE_SIZE) else {
                return false;
            };
            page = next;
        }
        true
    }

    /// Record how the range just mapped is inherited by a forked child.
    ///
    /// The record is stored outside the VMA tree so `PROTECT` and partial `UNMAP` keep the
    /// mapping's fork behaviour while they split the tree. `identity` names the object handle
    /// when the mapping came from one; a `NOFORK` mapping with a verifiable object handle is
    /// dropped from the child's table as well.
    pub fn set_inherit(
        &mut self,
        start: u64,
        len: u64,
        mode: MapInherit,
        identity: InheritIdentity,
    ) {
        let index = self.inherit.partition_point(|range| range.start < start);
        self.inherit.insert(
            index,
            InheritRange {
                start,
                len,
                mode,
                identity,
            },
        );
    }

    /// `NOFORK` mappings whose object handle must not exist in the child.
    pub fn nofork_handles(&self) -> Vec<NoforkHandle> {
        let mut handles: Vec<NoforkHandle> = Vec::new();
        for range in &self.inherit {
            if range.mode != MapInherit::NoFork
                || range.identity.handle == raven_abi::types::Handle::NONE.0
                || range.identity.object.is_none()
            {
                continue;
            }
            let entry = NoforkHandle {
                handle: range.identity.handle,
                object: range.identity.object,
            };
            if !handles
                .iter()
                .any(|existing| existing.handle == entry.handle)
            {
                handles.push(entry);
            }
        }
        handles
    }

    /// Handles referenced by mappings that *are* inherited (kept in the child).
    pub fn inherited_handles(&self) -> Vec<u32> {
        let mut handles = Vec::new();
        for range in &self.inherit {
            if range.mode != MapInherit::NoFork
                && range.identity.handle != raven_abi::types::Handle::NONE.0
                && !handles.contains(&range.identity.handle)
            {
                handles.push(range.identity.handle);
            }
        }
        handles
    }

    /// Map a zero-filled anonymous range. The range must already be free.
    ///
    /// Fresh read/write pages are allocated, zeroed and installed in bounded
    /// [`ANON_BATCH_PAGES`] transactions: one allocator lock window and one range publication per
    /// batch, with the whole range rolled back if any batch fails. A `PROT_NONE` reservation keeps
    /// the per-page path because its ancestors and leaf have different privilege requirements.
    pub fn map_anonymous(&mut self, vaddr: u64, len: u64, prot: u8) -> Result<(), Errno> {
        let pages = pages_in(len)?;
        let pages_usize = usize::try_from(pages).map_err(|_| Errno::ENOMEM)?;
        self.vmas.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        let mut mapped_frames: Vec<frame::PhysAddr> = Vec::new();
        if prot != 0 {
            mapped_frames
                .try_reserve_exact(pages_usize)
                .map_err(|_| Errno::ENOMEM)?;
        }
        self.vmas
            .insert(vaddr, len, prot, Backing::Anonymous)
            .map_err(vma_errno)?;
        if prot == 0 {
            // A `PROT_NONE` anonymous range is a reservation: no frame is committed until a
            // `PROTECT` makes it accessible and the first access takes the zero-fill fault
            // (NetBSD `uvm_fault.c::uvmfault_anonget`). The pthread stack reservation and its
            // guard use this shape.
            self.bump_generation();
            return Ok(());
        }
        let flags = leaf_flags(prot, prot & (prot::WRITE as u8) != 0);
        let trace = trace_s915();
        let free_before = if trace { frame::stats().free_bytes } else { 0 };
        let mut mapped = 0u64;
        let mut allocated = 0u64;
        let mut alloc_batches = 0u64;
        let mut leaf_batches = 0u64;
        let mut freed = 0u64;
        let mut failure = None;
        let mut incomplete_rollback = false;
        let mut unresolved_leaf = false;
        let mut current_installed = 0usize;
        if let Ok(mut mapper) = self.aspace.mapper() {
            while mapped < pages {
                let remaining = pages.saturating_sub(mapped);
                let Some(virt) =
                    VirtAddr::new(vaddr.saturating_add(mapped.saturating_mul(PAGE_SIZE)))
                else {
                    failure = Some(Errno::EINVAL);
                    break;
                };
                let Ok(count) = usize::try_from(remaining.min(ANON_BATCH_PAGES as u64)) else {
                    failure = Some(Errno::ENOMEM);
                    break;
                };
                let mut frames = [frame::PhysAddr(0); ANON_BATCH_PAGES];
                let Some(batch) = frames.get_mut(..count) else {
                    failure = Some(Errno::ENOMEM);
                    break;
                };
                // One allocator lock window and one zeroing pass per bounded batch; a short batch
                // is an exhausted pool, so the next iteration reports it. The leaves are fresh
                // and unpublished, so one `map_fresh_pages` transaction installs them and
                // publishes a single range invalidation (FreeBSD `pmap_qenter`).
                let count = frame::alloc_zeroed_batch(batch);
                if count == 0 {
                    failure = Some(Errno::ENOMEM);
                    break;
                }
                allocated = allocated.saturating_add(count as u64);
                alloc_batches = alloc_batches.saturating_add(1);
                let Some(allocated_frames) = frames.get(..count) else {
                    failure = Some(Errno::ENOMEM);
                    break;
                };
                let mut mapped_batch = [PhysAddr(0); ANON_BATCH_PAGES];
                for (slot, physical) in mapped_batch.iter_mut().zip(allocated_frames.iter()) {
                    *slot = PhysAddr(physical.0);
                }
                let Some(batch) = mapped_batch.get(..count) else {
                    failure = Some(Errno::ENOMEM);
                    break;
                };
                let mut outcomes = [FreshFrameOutcome::NeverInstalled; ANON_BATCH_PAGES];
                let Some(outcome_slice) = outcomes.get_mut(..count) else {
                    failure = Some(Errno::ENOMEM);
                    break;
                };
                match mapper.map_fresh_pages_recorded(virt, batch, flags, outcome_slice) {
                    Ok(leaves) => {
                        for physical in allocated_frames.iter().take(count) {
                            mapped_frames.push(*physical);
                        }
                        mapped = mapped.saturating_add(leaves);
                        leaf_batches = leaf_batches.saturating_add(1);
                    }
                    Err(error) => {
                        current_installed = outcome_slice
                            .iter()
                            .take_while(|outcome| {
                                matches!(
                                    outcome,
                                    FreshFrameOutcome::Installed
                                        | FreshFrameOutcome::Cleared
                                        | FreshFrameOutcome::Unresolved
                                )
                            })
                            .count();
                        let (batch_freed, batch_retained, batch_unresolved) =
                            reconcile_fresh_outcomes(allocated_frames, outcome_slice);
                        freed = freed.saturating_add(batch_freed);
                        unresolved_leaf |= batch_unresolved;
                        if error == MapError::RollbackIncomplete || batch_retained {
                            incomplete_rollback = true;
                        }
                        failure = Some(map_errno(error));
                        break;
                    }
                }
            }
        } else {
            failure = Some(Errno::ENOMEM);
        }
        if let Some(error) = failure {
            // `mapped` counts leaves, not bytes. Keep it in pages until the fence length is
            // constructed so a failure after the first 64-page batch fences the right prefix.
            let prior_pages = mapped;
            if !mapped_frames.is_empty() {
                let (rollback_freed, rollback_incomplete, rollback_unresolved) =
                    self.rollback_anonymous_frames(vaddr, &mapped_frames);
                freed = freed.saturating_add(rollback_freed);
                unresolved_leaf |= rollback_unresolved;
                if rollback_incomplete {
                    incomplete_rollback = true;
                }
            }
            // A failed fresh map must not leave a VMA claiming pre-existing leaves or acquiring
            // frames quarantined above. Unresolved frames stay under their durable record and
            // their virtual prefix stays reserved so no new reservation can acquire the slot.
            let fence_pages = if unresolved_leaf {
                prior_pages.saturating_add(u64::try_from(current_installed).unwrap_or(u64::MAX))
            } else {
                0
            };
            if fence_pages == 0 {
                let _ = self.vmas.remove(vaddr, len);
            } else {
                let fence_len = fence_pages.saturating_mul(PAGE_SIZE);
                if self.vmas.remove(vaddr, len).is_err()
                    || self
                        .vmas
                        .insert(vaddr, fence_len, prot, Backing::Anonymous)
                        .is_err()
                {
                    crate::arch::halt();
                }
                self.bump_generation();
            }
            if trace {
                let present = self.present_pages(vaddr, pages);
                trace_s915_failed(S915Trace {
                    len,
                    pages,
                    alloc_batches,
                    leaf_batches,
                    frames: mapped,
                    allocated,
                    freed,
                    present,
                    free_before,
                });
            }
            return Err(if incomplete_rollback {
                Errno::EIO
            } else {
                error
            });
        }
        if trace {
            trace_s915_mapped(S915Trace {
                len,
                pages,
                alloc_batches,
                leaf_batches,
                frames: mapped,
                allocated,
                freed,
                present: 0,
                free_before,
            });
        }
        self.bump_generation();
        Ok(())
    }

    /// Apply one validated process-break change to this address space.
    ///
    /// Growth maps fresh zero-filled writable pages through [`Self::map_anonymous`], which
    /// releases every page it mapped and removes the VMA when allocation fails, so a failed
    /// grow leaves the address space unchanged. A collision with any existing VMA is reported
    /// as `ENOMEM`, the break contract's allocation failure (Illumos `as_map` and Linux
    /// `do_brk` both fail that way). Shrink returns the deferred frame release the caller must
    /// finish after dropping the address-space lock.
    pub fn set_break(&mut self, change: BreakChange) -> Result<Option<UnmapDeferred>, Errno> {
        match change.action() {
            BreakAction::None => Ok(None),
            BreakAction::Grow { start, len } => {
                self.map_anonymous(start, len, (prot::READ | prot::WRITE) as u8)
                    .map_err(|error| {
                        if error == Errno::EEXIST {
                            Errno::ENOMEM
                        } else {
                            error
                        }
                    })?;
                Ok(None)
            }
            BreakAction::Shrink { start, len } => self.unmap(start, len).map(Some),
        }
    }

    /// Map a private copy-on-write view of initfs bytes at `offset`.
    ///
    /// The requested range must lie inside the verified boot witness. A fresh range is installed
    /// in bounded 4 KiB batches, each published with one range invalidation; the batch is only for
    /// previously unmapped leaves. `PROT_NONE` keeps the direct per-page path so its user-
    /// traversable ancestors and supervisor-only leaf are published together.
    pub fn map_initfs(
        &mut self,
        vaddr: u64,
        len: u64,
        offset: u64,
        prot: u8,
        max_prot: u8,
    ) -> Result<(), Errno> {
        let (base, _) = initfs_physical_range().ok_or(Errno::EINVAL)?;
        // The verified witness is the mapping authority: refuse a range the strict boot parse did
        // not cover so unverified bytes never reach a user address space.
        initfs::verified_range(offset, len).ok_or(Errno::EINVAL)?;
        self.vmas.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        self.vmas
            .insert_with_max(vaddr, len, prot, max_prot, Backing::Initfs { offset })
            .map_err(vma_errno)?;
        let pages = pages_in(len)?;
        // Writable file pages start read-only; the first write fault copies the page.
        let flags = leaf_flags(prot, false);
        let mut mapped = 0u64;
        let mut batches = 0u64;
        let mut failure = None;
        let mut incomplete_rollback = false;
        let mut failed_batch_pages = 0u64;
        let mut failed_batch_unresolved = false;
        if let Ok(mut mapper) = self.aspace.mapper() {
            if prot == 0 {
                // A `PROT_NONE` reservation needs user-traversable ancestors but a supervisor-only
                // leaf, so it uses the direct per-page path rather than the fresh batch.
                while mapped < pages {
                    let Some(virt) =
                        VirtAddr::new(vaddr.saturating_add(mapped.saturating_mul(PAGE_SIZE)))
                    else {
                        failure = Some(Errno::EINVAL);
                        break;
                    };
                    let physical = base
                        .checked_add(offset)
                        .and_then(|value| value.checked_add(mapped.saturating_mul(PAGE_SIZE)))
                        .ok_or(Errno::EINVAL);
                    let physical = match physical {
                        Ok(physical) => physical,
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    };
                    match map_user_page(&mut mapper, virt, PhysAddr(physical), prot, flags) {
                        Ok(()) => {
                            mapped = mapped.saturating_add(1);
                            batches = batches.saturating_add(1);
                        }
                        Err(error) => {
                            failure = Some(map_errno(error));
                            break;
                        }
                    }
                }
            } else {
                // Contiguous initfs bytes are fresh, unpublished leaves. Install at most
                // `INITFS_BATCH_PAGES` per transaction and publish one range invalidation per
                // batch, as `paging::heap_frames` does. Huge leaves are not used: a write fault
                // splits the private COW copy with a single 4 KiB unmap.
                while mapped < pages {
                    let count =
                        pages.saturating_sub(mapped).min(INITFS_BATCH_PAGES as u64) as usize;
                    let mut frames = [PhysAddr(0); INITFS_BATCH_PAGES];
                    let mut physical = base
                        .checked_add(offset)
                        .and_then(|value| value.checked_add(mapped.saturating_mul(PAGE_SIZE)));
                    let mut valid = true;
                    for slot in frames.iter_mut().take(count) {
                        let Some(address) = physical else {
                            valid = false;
                            break;
                        };
                        *slot = PhysAddr(address);
                        physical = address.checked_add(PAGE_SIZE);
                    }
                    if !valid {
                        failure = Some(Errno::EINVAL);
                        break;
                    }
                    let Some(virt) =
                        VirtAddr::new(vaddr.saturating_add(mapped.saturating_mul(PAGE_SIZE)))
                    else {
                        failure = Some(Errno::EINVAL);
                        break;
                    };
                    let Some(batch) = frames.get(..count) else {
                        failure = Some(Errno::EINVAL);
                        break;
                    };
                    let mut outcomes = [FreshFrameOutcome::NeverInstalled; INITFS_BATCH_PAGES];
                    let Some(outcome_slice) = outcomes.get_mut(..count) else {
                        failure = Some(Errno::EINVAL);
                        break;
                    };
                    match mapper.map_fresh_pages_recorded(virt, batch, flags, outcome_slice) {
                        Ok(leaves) => {
                            if prot & (prot::EXEC as u8) != 0 {
                                for &physical in batch {
                                    publish_executable(physical, prot);
                                }
                            }
                            mapped = mapped.saturating_add(leaves);
                            batches = batches.saturating_add(1);
                        }
                        Err(error) => {
                            // The mapper has already attempted to clear this batch. Retain the
                            // installed prefix only when one of its leaves is unresolved; the
                            // conflicting/never-installed slot and all later slots are excluded.
                            let installed = outcome_slice
                                .iter()
                                .take_while(|outcome| {
                                    matches!(
                                        outcome,
                                        FreshFrameOutcome::Installed
                                            | FreshFrameOutcome::Cleared
                                            | FreshFrameOutcome::Unresolved
                                    )
                                })
                                .count();
                            failed_batch_pages = u64::try_from(installed).unwrap_or(u64::MAX);
                            failed_batch_unresolved =
                                outcome_slice.iter().take(installed).any(|outcome| {
                                    matches!(
                                        outcome,
                                        FreshFrameOutcome::Installed
                                            | FreshFrameOutcome::Unresolved
                                    )
                                });
                            if prot & (prot::EXEC as u8) != 0 {
                                for (index, outcome) in outcome_slice.iter().enumerate() {
                                    if *outcome == FreshFrameOutcome::Unresolved
                                        && let Some(physical) = batch.get(index)
                                    {
                                        publish_executable(*physical, prot);
                                    }
                                }
                            }
                            if error == MapError::RollbackIncomplete || failed_batch_unresolved {
                                incomplete_rollback = true;
                            }
                            failure = Some(map_errno(error));
                            break;
                        }
                    }
                }
            }
        } else {
            failure = Some(Errno::ENOMEM);
        }
        if let Some(error) = failure {
            // `mapped` counts successful batches in pages. A failed batch has already been
            // rolled back by the mapper; add its installed prefix only when an unresolved leaf
            // survives, stopping before the conflicting or never-installed slot.
            let retained_pages = mapped.saturating_add(if failed_batch_unresolved {
                failed_batch_pages
            } else {
                0
            });
            if !incomplete_rollback && !self.rollback_foreign(vaddr, mapped) {
                incomplete_rollback = true;
            }
            if incomplete_rollback && retained_pages > 0 {
                let prefix_len = retained_pages.saturating_mul(PAGE_SIZE);
                if self.vmas.remove(vaddr, len).is_err()
                    || self
                        .vmas
                        .insert_with_max(
                            vaddr,
                            prefix_len,
                            prot,
                            max_prot,
                            Backing::Initfs { offset },
                        )
                        .is_err()
                {
                    crate::arch::halt();
                }
                self.bump_generation();
            } else {
                let _ = self.vmas.remove(vaddr, len);
            }
            return Err(if incomplete_rollback {
                Errno::EIO
            } else {
                error
            });
        }
        self.bump_generation();
        kdebug!("initfs-map: offset={offset} len={len} leaves={mapped} batches={batches}");
        Ok(())
    }

    /// Map a memory object, shared or private copy-on-write.
    #[allow(clippy::too_many_arguments)] // range, object offset, protection, ceiling, object, sharing
    pub fn map_memobj(
        &mut self,
        vaddr: u64,
        len: u64,
        offset: u64,
        prot: u8,
        max_prot: u8,
        object: Arc<MemObject>,
        shared: bool,
        grant: Option<Arc<crate::syscall::file_backing::FileMapGrant>>,
    ) -> Result<(), Errno> {
        self.map_memobj_with_hold(
            vaddr, len, offset, prot, max_prot, object, shared, grant, None,
        )
    }

    /// A copied library text tail owns a grant but has no pager backing.
    /// Publish that hold together with the mapping, including on fork/split.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn map_memobj_with_hold(
        &mut self,
        vaddr: u64,
        len: u64,
        offset: u64,
        prot: u8,
        max_prot: u8,
        object: Arc<MemObject>,
        shared: bool,
        grant: Option<Arc<crate::syscall::file_backing::FileMapGrant>>,
        text_hold: Option<Arc<crate::syscall::file_backing::FileMapGrant>>,
    ) -> Result<(), Errno> {
        let object_len = object.len();
        let end = offset.checked_add(len).ok_or(Errno::EINVAL)?;
        if end > object_len {
            return Err(Errno::EINVAL);
        }
        self.objects.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        self.vmas.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        let pages = pages_in(len)?;
        // A managed file may be entirely resident from an earlier client.
        // Enter its clean pages read-only until an actual write fault, as
        // in NetBSD uvm_fault_lower_enter. A writable VMA alone must not
        // turn a cache hit into a disk write on unmap or exit.
        let writable = grant.is_none() && shared && prot & (prot::WRITE as u8) != 0;
        let flags = leaf_flags(prot, writable);
        let mut writable_pages: Vec<u64> = Vec::new();
        if writable {
            writable_pages
                .try_reserve(usize::try_from(pages).unwrap_or(0))
                .map_err(|_| Errno::ENOMEM)?;
        }
        self.vmas
            .insert_with_max(vaddr, len, prot, max_prot, Backing::Anonymous)
            .map_err(vma_errno)?;
        let mut failure = None;
        let mut attempted = 0u64;
        if let Ok(mut mapper) = self.aspace.mapper() {
            let mut page = 0u64;
            while page < pages {
                let Some(virt) =
                    VirtAddr::new(vaddr.saturating_add(page.saturating_mul(PAGE_SIZE)))
                else {
                    attempted = page;
                    failure = Some(Errno::EINVAL);
                    break;
                };
                let object_page = (offset / PAGE_SIZE).saturating_add(page);
                let Some(physical) = object.frame_at(object_page) else {
                    if object.is_paged() {
                        page = page.saturating_add(1);
                        continue;
                    }
                    attempted = page;
                    failure = Some(Errno::EINVAL);
                    break;
                };
                publish_executable(PhysAddr(physical), prot);
                match map_user_page(&mut mapper, virt, PhysAddr(physical), prot, flags) {
                    Ok(()) => {
                        if grant.is_some() {
                            trace_file_leaf(
                                self.space_id,
                                object.id(),
                                object_page,
                                physical,
                                prot,
                                virt.data(),
                            );
                        }
                        if writable {
                            // C18: a shared writable mapping is conservatively dirty. The alias
                            // count keeps the page from being declared clean while this PTE can
                            // still store without another dirty hook.
                            object.mark_dirty(object_page);
                            object.writable_alias_mapped(object_page);
                            writable_pages.push(object_page);
                        }
                    }
                    Err(error) => {
                        attempted = page;
                        failure = Some(map_errno(error));
                        break;
                    }
                }
                page = page.saturating_add(1);
            }
        } else {
            failure = Some(Errno::ENOMEM);
        }
        if let Some(error) = failure {
            // Only pages processed before the failed slot can hold leaves installed by this call.
            if self.rollback_foreign(vaddr, attempted) {
                for object_page in writable_pages {
                    object.writable_alias_unmapped(object_page);
                }
                let _ = self.vmas.remove(vaddr, len);
                return Err(error);
            }
            if attempted == 0 {
                let _ = self.vmas.remove(vaddr, len);
                return Err(Errno::EIO);
            }
            for object_page in writable_pages {
                let mapping_page = object_page.saturating_sub(offset / PAGE_SIZE);
                let address = vaddr.saturating_add(mapping_page.saturating_mul(PAGE_SIZE));
                let unresolved = match VirtAddr::new(address) {
                    Some(virt) => match self.aspace.mapper() {
                        Ok(mut mapper) => match mapper.translate_checked(virt) {
                            Ok(Some((mapped, _, _))) => {
                                mapped.0 == object.frame_at(object_page).unwrap_or(u64::MAX)
                            }
                            Ok(None) => false,
                            Err(_) => true,
                        },
                        Err(_) => true,
                    },
                    None => true,
                };
                if !unresolved {
                    object.writable_alias_unmapped(object_page);
                }
            }
            let prefix_len = attempted.saturating_mul(PAGE_SIZE);
            if self.vmas.remove(vaddr, len).is_err()
                || self
                    .vmas
                    .insert_with_max(vaddr, prefix_len, prot, max_prot, Backing::Anonymous)
                    .is_err()
            {
                // Cannot reconstruct the foreign prefix owner after rolling back; stop rather
                // than drop the object/grant reference under surviving PTEs.
                crate::arch::halt();
            }
            object.add_client_ref();
            self.insert_object(ObjectMapping {
                id: next_mapping_id(),
                start: vaddr,
                len: prefix_len,
                offset,
                object,
                grant,
                text_hold,
                shared,
                next_file_fault: 0,
            });
            return Err(Errno::EIO);
        }
        object.add_client_ref();
        self.insert_object(ObjectMapping {
            id: next_mapping_id(),
            start: vaddr,
            len,
            offset,
            object,
            grant,
            text_hold,
            shared,
            next_file_fault: 0,
        });
        self.bump_generation();
        Ok(())
    }

    /// Tie a privately initialized executable page to the original file's text hold.
    pub(crate) fn hold_exec_tail(
        &mut self,
        start: u64,
        grant: Arc<crate::syscall::file_backing::FileMapGrant>,
    ) -> Result<(), Errno> {
        let index = self
            .objects
            .partition_point(|mapping| mapping.start < start);
        let mapping = self.objects.get_mut(index).ok_or(Errno::EINVAL)?;
        if mapping.start != start || mapping.grant.is_some() {
            return Err(Errno::EINVAL);
        }
        mapping.text_hold = Some(grant);
        Ok(())
    }

    /// E06 audit: an actual tail is one page. Give its hold to a scratch
    /// three-page mapping so unmapping the middle exercises both split sides.
    pub(crate) fn audit_exec_tail_split(
        &mut self,
        grant: &Arc<crate::syscall::file_backing::FileMapGrant>,
    ) -> Result<(), Errno> {
        let start = USER_MIN + PAGE_SIZE;
        let right = start + 2 * PAGE_SIZE;
        let rx = (prot::READ | prot::EXEC) as u8;
        let initial_refs = Arc::strong_count(grant);
        let object = MemObject::new(3)?;
        self.map_memobj(start, 3 * PAGE_SIZE, 0, rx, rx, object, false, None)?;
        self.hold_exec_tail(start, grant.clone())?;
        if !self.unmap(start + PAGE_SIZE, PAGE_SIZE)?.finish() {
            return Err(Errno::EIO);
        }
        let holds_page = |space: &Self, address, offset| {
            space.objects.iter().any(|mapping| {
                mapping.start == address
                    && mapping.len == PAGE_SIZE
                    && mapping.offset == offset
                    && mapping
                        .text_hold
                        .as_ref()
                        .is_some_and(|hold| Arc::ptr_eq(hold, grant))
            })
        };
        if !holds_page(self, start, 0) || !holds_page(self, right, 2 * PAGE_SIZE) {
            return Err(Errno::EPROTO);
        }
        if !self.unmap(start, PAGE_SIZE)?.finish() || !holds_page(self, right, 2 * PAGE_SIZE) {
            return Err(Errno::EPROTO);
        }
        if !self.unmap(right, PAGE_SIZE)?.finish() || Arc::strong_count(grant) != initial_refs {
            return Err(Errno::EPROTO);
        }
        Ok(())
    }

    /// Keep range clipping valid for fixed mappings and rollback, which can
    /// arrive in any VA order. Fork copies the already sorted source.
    fn insert_object(&mut self, mapping: ObjectMapping) {
        let index = self.objects.partition_point(|m| m.start < mapping.start);
        self.objects.insert(index, mapping);
    }

    /// Replace an existing image VMA with a kernel-owned private object.
    ///
    /// The caller has authenticated the bytes and owns `object`; the range must already be one
    /// VMA of exactly `len` bytes. The target is threadless under the process state lock, so its
    /// image pages have never been write-faulted and the old PTEs belong to the image object;
    /// replacing them drops only the target's reference to frames the object still owns. The VMA
    /// stays in place (same vaddr, length and protection) and the object side table now names the
    /// private object, so a later alias of the original object cannot reach the sealed code or its
    /// control data.
    pub fn remap_image_private(
        &mut self,
        start: u64,
        len: u64,
        prot: u8,
        object: Arc<MemObject>,
    ) -> Result<ProtectDeferred, Errno> {
        if overlaps_capture_window(start, len) {
            return Err(Errno::EINVAL);
        }
        let vma = self.vmas.find(start).ok_or(Errno::ENOEXEC)?;
        if vma.start() != start || vma.len() != len || vma.prot() != prot {
            return Err(Errno::ENOEXEC);
        }
        if object.len() < len {
            return Err(Errno::EINVAL);
        }
        let pages = pages_in(len)?;
        let root = self.root().0;
        // Removing the old object range may split once and insert the replacement mapping:
        // reserve both slots before any page-table mutation.
        self.objects.try_reserve(2).map_err(|_| Errno::ENOMEM)?;
        let Some(lease) = ROOT_LIFECYCLE.lease_root(root, self.root_incarnation()) else {
            return Err(Errno::ENOMEM);
        };
        let flags = leaf_flags(prot, false);
        {
            let mut mapper = self.aspace.mapper().map_err(map_errno)?;
            let mut page = 0u64;
            while page < pages {
                let Some(virt) =
                    VirtAddr::new(start.saturating_add(page.saturating_mul(PAGE_SIZE)))
                else {
                    return Err(Errno::EINVAL);
                };
                let Some(physical) = object.frame_at(page) else {
                    return Err(Errno::ENOMEM);
                };
                crate::process::exec::spawn_policy::prepare_rebind(physical, prot, |frame| {
                    publish_executable(PhysAddr(frame), prot);
                })?;
                // The old executable page is read-only and the target has no thread, so its
                // frame is owned by the image object, not by a private copy this space must free.
                let _ = mapper.unmap(virt);
                map_user_page(&mut mapper, virt, PhysAddr(physical), prot, flags)
                    .map_err(map_errno)?;
                page = page.saturating_add(1);
            }
        }
        self.remove_object_range(start, len);
        object.add_client_ref();
        self.insert_object(ObjectMapping {
            id: next_mapping_id(),
            start,
            len,
            offset: 0,
            object,
            grant: None,
            text_hold: None,
            shared: false,
            next_file_fault: 0,
        });
        self.bump_generation();
        Ok(ProtectDeferred {
            start,
            len,
            root,
            covered: Vec::new(),
            _lease: lease,
        })
    }

    /// Check logical permissions before inspecting a user-copy leaf. `false` means that
    /// a legitimate access still needs a first fault or a private COW page.
    pub(crate) fn user_copy_page_ready(&mut self, page: u64, write: bool) -> Result<bool, Errno> {
        let permission = if write { prot::WRITE } else { prot::READ } as u8;
        // The protected IPC window's covering VMA is only a reservation. The
        // kernel publishes and revokes its actual access through the user leaf.
        let capture = is_capture_address(page);
        let (vmas, _, mut mapper) = self.user_mappings().map_err(map_errno)?;
        if !capture
            && !vmas
                .find(page)
                .is_some_and(|vma| vma.prot() & permission != 0)
        {
            return Err(Errno::EFAULT);
        }
        let virt = VirtAddr::new(page).ok_or(Errno::EFAULT)?;
        let Some((_, flags, _)) = mapper.translate(virt) else {
            return if capture {
                Err(Errno::EFAULT)
            } else {
                Ok(false)
            };
        };
        if !flags.is_user() || capture && write && !flags.is_writable() {
            return Err(Errno::EFAULT);
        }
        Ok(!write || flags.is_writable())
    }

    /// Check one page for a nonblocking, non-device trace access.
    #[cfg(feature = "boot-modules")]
    pub(crate) fn probe_user_page(&mut self, address: u64, write: bool) -> bool {
        let permission = if write { prot::WRITE } else { prot::READ } as u8;
        if !self
            .vmas
            .find(address)
            .is_some_and(|vma| vma.prot() & permission != 0)
        {
            return false;
        }
        let (Ok(mut mapper), Some(virt)) = (self.aspace.mapper(), VirtAddr::new(address)) else {
            return false;
        };
        mapper.translate(virt).is_some_and(|(_, flags, _)| {
            flags.is_user()
                && (!write || flags.is_writable())
                && !flags.contains(PageFlags::from_bits(raven_rmm::page::CACHE_DISABLE))
        })
    }

    /// Read `out.len()` bytes at `address` from this address space's present pages.
    ///
    /// The credential constructor uses this to inspect the C8 start stack of a threadless child.
    /// The range must be readable in a live VMA and every page must have a present PTE; a pager
    /// page that has not been faulted is not readable here and yields `EFAULT`.
    pub fn read_user(&mut self, address: u64, out: &mut [u8]) -> Result<(), Errno> {
        let mut done = 0usize;
        while done < out.len() {
            let current = address
                .checked_add(u64::try_from(done).map_err(|_| Errno::EFAULT)?)
                .ok_or(Errno::EFAULT)?;
            let page = current & !(PAGE_SIZE - 1);
            let inside = usize::try_from(current & (PAGE_SIZE - 1)).map_err(|_| Errno::EFAULT)?;
            let chunk = out.len().saturating_sub(done).min(
                usize::try_from(PAGE_SIZE)
                    .map_err(|_| Errno::EFAULT)?
                    .saturating_sub(inside),
            );
            let vma = self.vmas.find(current).ok_or(Errno::EFAULT)?;
            if vma.prot() & (prot::READ as u8) == 0 {
                return Err(Errno::EFAULT);
            }
            let mut mapper = self.aspace.mapper().map_err(map_errno)?;
            let virt = VirtAddr::new(page).ok_or(Errno::EFAULT)?;
            let (physical, _, _) = mapper.translate(virt).ok_or(Errno::EFAULT)?;
            let source = frame::phys_to_virt(frame::PhysAddr(physical.0));
            if source.is_null() {
                return Err(Errno::EFAULT);
            }
            // SAFETY: `physical` is the present frame backing `page`, `inside + chunk` stays in
            // that page, and `done + chunk` stays in `out`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    source.add(inside),
                    out.as_mut_ptr().add(done),
                    chunk,
                );
            }
            done = done.saturating_add(chunk);
        }
        Ok(())
    }

    /// Break constructor aliases before examining an elevated first stack. Only
    /// ordinary private memory objects can supply this ABI stack. The fresh
    /// child has never run, so no remote CPU can have translations to retire.
    pub(crate) fn detach_start_stack(&mut self, start: u64, end: u64) -> Result<(), Errno> {
        if end.saturating_sub(start) > 256 * 1024
            || !self.objects.iter().any(|m| {
                m.start == start
                    && m.start.checked_add(m.len) == Some(end)
                    && !m.shared
                    && !m.object.is_paged()
            })
        {
            return Err(Errno::EPERM);
        }
        let mut page = start;
        while page < end {
            self.resolve_fault(page, raven_pager::FaultAccess::Write)
                .map_err(|error| match error {
                    FaultError::Errno(error) => error,
                    _ => Errno::EPERM,
                })?;
            page = page.checked_add(PAGE_SIZE).ok_or(Errno::EFAULT)?;
        }
        Ok(())
    }

    /// Write `data` at `address` into this address space's present pages.
    ///
    /// Used by the credential boundary to rewrite the start-stack auxv before the first thread
    /// exists. The VMA must be writable; a private read-only PTE is written through its present
    /// frame because a threadless target cannot have a copy-on-write copy yet.
    pub fn write_user(&mut self, address: u64, data: &[u8]) -> Result<(), Errno> {
        let mut done = 0usize;
        while done < data.len() {
            let current = address
                .checked_add(u64::try_from(done).map_err(|_| Errno::EFAULT)?)
                .ok_or(Errno::EFAULT)?;
            let page = current & !(PAGE_SIZE - 1);
            let inside = usize::try_from(current & (PAGE_SIZE - 1)).map_err(|_| Errno::EFAULT)?;
            let chunk = data.len().saturating_sub(done).min(
                usize::try_from(PAGE_SIZE)
                    .map_err(|_| Errno::EFAULT)?
                    .saturating_sub(inside),
            );
            let vma = self.vmas.find(current).ok_or(Errno::EFAULT)?;
            if vma.prot() & (prot::WRITE as u8) == 0 {
                return Err(Errno::EFAULT);
            }
            let mut mapper = self.aspace.mapper().map_err(map_errno)?;
            let virt = VirtAddr::new(page).ok_or(Errno::EFAULT)?;
            let (physical, _, _) = mapper.translate(virt).ok_or(Errno::EFAULT)?;
            let destination = frame::phys_to_virt(frame::PhysAddr(physical.0));
            if destination.is_null() {
                return Err(Errno::EFAULT);
            }
            // SAFETY: `physical` is the present frame backing `page`, `inside + chunk` stays in
            // that page, and `done + chunk` stays in `data`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data.as_ptr().add(done),
                    destination.add(inside),
                    chunk,
                );
            }
            done = done.saturating_add(chunk);
        }
        Ok(())
    }

    /// Clone `source` into this empty address space for `PROC_FORK`.
    ///
    /// Anonymous private frames (including private copies of initfs and pager pages) are mapped
    /// read-only in both spaces and registered in the shared-frame table. The parent's writable
    /// mappings become read-only so a write on either side takes the COW fault. `NOFORK` ranges
    /// are skipped, `ZERO_ON_FORK` ranges get fresh zeroed frames, shared object mappings keep
    /// their shared writability, and absent pager pages stay absent. Device windows (MMIO and
    /// DMA) are not inherited; the child keeps no mapping for them.
    ///
    /// Every parent page write-protection that needs a remote invalidation is appended to
    /// `parent_flushes`; this method never waits for an acknowledgement while the caller holds the
    /// parent and child address-space locks. The caller must release both locks and issue those
    /// shootdowns before returning a fork result.
    pub fn fork_clone_from(
        &mut self,
        source: &mut UserAddressSpace,
        parent_flushes: &mut Vec<(u64, u64)>,
    ) -> Result<(), Errno> {
        if self.vmas.len() != 1 || !self.objects.is_empty() {
            return Err(Errno::EINVAL);
        }
        let trace = trace_s928();
        let mut shared_pages = 0u64;
        // fork inherits the parent layout exactly; only exec draws a new one.
        self.mmap_base = source.mmap_base;
        self.stack_base = source.stack_base;
        let vmas: Vec<Vma> = source.vmas.iter().copied().collect();
        let objects = source.objects.clone();
        let inherit = source.inherit.clone();
        let mmio = source.mmio.clone();
        let dma: Vec<(u64, u64)> = source
            .dma
            .iter()
            .map(|mapping| (mapping.start, mapping.len))
            .collect();
        // Install the object side table before mapping any page: a later failure drops this
        // address space and `free_user_frames` must be able to tell object-owned pages from
        // private copies even when only part of the clone was built.
        for mapping in &objects {
            let mode = inherit
                .iter()
                .find(|range| range.contains(mapping.start))
                .map_or(MapInherit::Inherit, |range| range.mode);
            if mode == MapInherit::Inherit {
                let mut inherited = mapping.clone();
                inherited.next_file_fault = 0;
                self.objects.push(inherited);
            }
        }

        let mut parent_mapper = source.aspace.mapper().map_err(map_errno)?;

        for vma in vmas {
            if overlaps_capture_window(vma.start(), vma.len())
                || in_device_ranges(vma.start(), vma.len(), &mmio, &dma)
            {
                continue;
            }
            let entry = inherit
                .iter()
                .find(|range| range.contains(vma.start()))
                .copied();
            let mode = entry.map_or(MapInherit::Inherit, |range| range.mode);
            if mode == MapInherit::NoFork {
                continue;
            }
            let backing = if mode == MapInherit::ZeroOnFork {
                Backing::Anonymous
            } else {
                vma.backing()
            };
            self.vmas
                .insert_with_max(vma.start(), vma.len(), vma.prot(), vma.max_prot(), backing)
                .map_err(vma_errno)?;

            let pages = pages_in(vma.len())?;
            let mut child_mapper = self.aspace.mapper().map_err(map_errno)?;
            let mut page = 0u64;
            while page < pages {
                let Some(address) = vma.start().checked_add(page.saturating_mul(PAGE_SIZE)) else {
                    return Err(Errno::EINVAL);
                };
                let virt = VirtAddr::new(address).ok_or(Errno::EINVAL)?;
                if mode == MapInherit::ZeroOnFork {
                    let physical = frame::alloc_zeroed_frame().ok_or(Errno::ENOMEM)?;
                    let flags = leaf_flags(vma.prot(), vma.prot() & (prot::WRITE as u8) != 0);
                    if let Err(error) = map_user_page(
                        &mut child_mapper,
                        virt,
                        PhysAddr(physical.0),
                        vma.prot(),
                        flags,
                    ) {
                        let _ = frame::free_frame(physical);
                        return Err(map_errno(error));
                    }
                    page = page.saturating_add(1);
                    continue;
                }
                let Some((physical, pte_flags, _)) = parent_mapper.translate(virt) else {
                    // A pager-backed page that was never faulted has no PTE. Its object mapping
                    // is copied below, so the child faults it in through the pager path. An
                    // unbacked anonymous page stays absent in the child and zero-fills on its
                    // own first fault (`uvmfault_anonget`), so untouched stack pages are never
                    // shared or committed by fork.
                    if vma.backing() == Backing::Anonymous
                        || objects
                            .iter()
                            .any(|mapping| mapping.contains(address) && mapping.object.is_paged())
                    {
                        page = page.saturating_add(1);
                        continue;
                    }
                    return Err(Errno::EFAULT);
                };
                let private = private_frame(vma, &objects, address, physical.0);
                // Preserve a write trap installed by mapping or msync.
                // Fork must not silently bypass the first-store dirty hook.
                let writable = !private
                    && pte_flags.is_writable()
                    && vma.prot() & (prot::WRITE as u8) != 0
                    && objects
                        .iter()
                        .find(|mapping| mapping.contains(address))
                        .is_some_and(|mapping| mapping.shared);
                let pager_alias = if writable {
                    objects
                        .iter()
                        .find(|mapping| {
                            mapping.contains(address) && mapping.object.is_paged() && mapping.shared
                        })
                        .map(|mapping| {
                            let object_page = mapping
                                .offset
                                .saturating_add(address.saturating_sub(mapping.start))
                                / PAGE_SIZE;
                            (Arc::clone(&mapping.object), object_page)
                        })
                } else {
                    None
                };
                if private {
                    if !frame::share_frame(frame::PhysAddr(physical.0)) {
                        return Err(Errno::EFAULT);
                    }
                    shared_pages = shared_pages.saturating_add(1);
                }
                if let Err(error) = map_user_page(
                    &mut child_mapper,
                    virt,
                    PhysAddr(physical.0),
                    vma.prot(),
                    leaf_flags(vma.prot(), writable),
                ) {
                    if private {
                        frame::release_shared(frame::PhysAddr(physical.0));
                    }
                    return Err(map_errno(error));
                }
                if let Some((object, object_page)) = pager_alias {
                    object.writable_alias_mapped(object_page);
                }
                if private && pte_flags.is_writable() {
                    if let Err(error) = parent_mapper.protect(virt, leaf_flags(vma.prot(), false)) {
                        return Err(map_errno(error));
                    }
                    record_parent_flush(parent_flushes, address, PAGE_SIZE);
                }
                page = page.saturating_add(1);
            }
            self.inherit.push(InheritRange {
                start: vma.start(),
                len: vma.len(),
                mode,
                identity: entry.map_or_else(InheritIdentity::default, |range| range.identity),
            });
        }

        if trace && shared_pages > 0 {
            crate::kprintln!(
                "s928: fork shares={} share-releases=0 share-lookups={} share-compares=0 share-locks={}",
                shared_pages,
                shared_pages,
                shared_pages
            );
        }
        self.bump_generation();
        Ok(())
    }

    /// Resolve a futex address to a shared `(object id, byte offset)` key.
    ///
    /// Returns `Ok(None)` for a private or anonymous VMA (the caller keeps the
    /// `(pid, virtual address)` key), and `EINVAL` when the address is outside
    /// the VMA tree. A shared object mapping uses its object id and offset so
    /// two mappings of the same object at different VAs share a queue.
    pub fn shared_futex_key(&self, address: u64) -> Result<Option<(u64, u64)>, Errno> {
        if self.vmas.find(address).is_none() {
            return Err(Errno::EINVAL);
        }
        let Some(mapping) = self
            .objects
            .iter()
            .find(|mapping| mapping.contains(address))
        else {
            return Ok(None);
        };
        if !mapping.shared {
            return Ok(None);
        }
        let offset = address
            .checked_sub(mapping.start)
            .and_then(|delta| mapping.offset.checked_add(delta))
            .ok_or(Errno::EINVAL)?;
        Ok(Some((mapping.object.id(), offset)))
    }

    /// Shared-futex byte range covered by `[start, start + len)`, if shared.
    pub fn shared_futex_range(&self, start: u64, len: u64) -> Option<(u64, u64, u64)> {
        let end = start.checked_add(len)?;
        let mapping = self.objects.iter().find(|mapping| {
            mapping.shared
                && mapping.start <= start
                && mapping.start.saturating_add(mapping.len) >= end
        })?;
        let offset_start = mapping
            .offset
            .checked_add(start.checked_sub(mapping.start)?)?;
        let offset_end = mapping
            .offset
            .checked_add(end.checked_sub(mapping.start)?)?;
        Some((mapping.object.id(), offset_start, offset_end))
    }

    /// Map a device window at `physical` for `len` bytes, uncached and never executable.
    ///
    /// The physical pages belong to hardware: unmapping releases the page-table entries but never
    /// returns them to the frame allocator.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))] // S21a device mappings are x86-64.
    pub fn map_mmio(
        &mut self,
        vaddr: u64,
        len: u64,
        physical: u64,
        writable: bool,
    ) -> Result<(), Errno> {
        if len == 0 || !vaddr.is_multiple_of(PAGE_SIZE) || !physical.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        let protection = if writable {
            (prot::READ | prot::WRITE) as u8
        } else {
            prot::READ as u8
        };
        self.vmas.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        self.mmio.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        self.vmas
            .insert(vaddr, len, protection, Backing::Anonymous)
            .map_err(vma_errno)?;
        let pages = pages_in(len)?;
        let flags = if writable {
            PageFlags::user_rw().union(PageFlags::mmio_attribute())
        } else {
            PageFlags::user_ro().union(PageFlags::mmio_attribute())
        };
        let mut mapped = 0u64;
        let mut failure = None;
        if let Ok(mut mapper) = self.aspace.mapper() {
            let mut page = 0u64;
            while page < pages {
                let Some(virt) =
                    VirtAddr::new(vaddr.saturating_add(page.saturating_mul(PAGE_SIZE)))
                else {
                    failure = Some(Errno::EINVAL);
                    break;
                };
                let Some(address) = physical.checked_add(page.saturating_mul(PAGE_SIZE)) else {
                    failure = Some(Errno::EINVAL);
                    break;
                };
                match mapper.map(virt, PhysAddr(address), flags, PageSize::Size4K) {
                    Ok(()) => mapped = mapped.saturating_add(1),
                    Err(error) => {
                        failure = Some(map_errno(error));
                        break;
                    }
                }
                page = page.saturating_add(1);
            }
        } else {
            failure = Some(Errno::ENOMEM);
        }
        if let Some(error) = failure {
            if self.rollback_foreign(vaddr, mapped) {
                let _ = self.vmas.remove(vaddr, len);
                return Err(error);
            }
            if mapped == 0 {
                let _ = self.vmas.remove(vaddr, len);
                return Err(Errno::EIO);
            }
            let prefix_len = mapped.saturating_mul(PAGE_SIZE);
            if self.vmas.remove(vaddr, len).is_err()
                || self
                    .vmas
                    .insert(vaddr, prefix_len, protection, Backing::Anonymous)
                    .is_err()
            {
                crate::arch::halt();
            }
            self.mmio.push(MmioMapping {
                start: vaddr,
                len: prefix_len,
            });
            return Err(Errno::EIO);
        }
        self.mmio.push(MmioMapping { start: vaddr, len });
        self.bump_generation();
        Ok(())
    }

    /// Map a DMA buffer at `offset` for `len` bytes.
    ///
    /// The frames are owned by the buffer object; the mapping keeps the buffer alive and unmapping
    /// never returns the frames to the frame allocator. x86-64 uses cached write-back unless the
    /// buffer was created with the non-cacheable flag; aarch64 always maps Normal-NC (MAIR attr2)
    pub fn map_dma(
        &mut self,
        vaddr: u64,
        len: u64,
        offset: u64,
        writable: bool,
        non_cacheable: bool,
        buffer: alloc::sync::Arc<crate::driver::DmaBuffer>,
    ) -> Result<(), Errno> {
        if len == 0 || !vaddr.is_multiple_of(PAGE_SIZE) || !offset.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        let end = offset.checked_add(len).ok_or(Errno::EINVAL)?;
        if end > buffer.len() {
            return Err(Errno::EINVAL);
        }
        let protection = if writable {
            (prot::READ | prot::WRITE) as u8
        } else {
            prot::READ as u8
        };
        self.vmas.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        self.dma.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        self.vmas
            .insert(vaddr, len, protection, Backing::Anonymous)
            .map_err(vma_errno)?;
        let pages = pages_in(len)?;
        let mut flags = if writable {
            PageFlags::user_rw()
        } else {
            PageFlags::user_ro()
        };
        if non_cacheable {
            // x86-64 selects the device attributes; aarch64 selects Normal-NC (MAIR attr2).
            // Without the flag the cached Normal-WB default stays, and the driver must bracket
            // every transfer with `DMA_SYNC` (contract C22).
            #[cfg(target_arch = "x86_64")]
            {
                flags = flags.union(PageFlags::mmio_attribute());
            }
            #[cfg(target_arch = "aarch64")]
            {
                flags = flags.union(PageFlags::from_bits(raven_rmm::page::NON_CACHEABLE));
            }
        }
        let mut mapped = 0u64;
        let mut failure = None;
        if let Ok(mut mapper) = self.aspace.mapper() {
            let mut page = 0u64;
            while page < pages {
                let Some(virt) =
                    VirtAddr::new(vaddr.saturating_add(page.saturating_mul(PAGE_SIZE)))
                else {
                    failure = Some(Errno::EINVAL);
                    break;
                };
                let Some(physical) = buffer.frame_at((offset / PAGE_SIZE).saturating_add(page))
                else {
                    failure = Some(Errno::EINVAL);
                    break;
                };
                match mapper.map(virt, PhysAddr(physical), flags, PageSize::Size4K) {
                    Ok(()) => mapped = mapped.saturating_add(1),
                    Err(error) => {
                        failure = Some(map_errno(error));
                        break;
                    }
                }
                page = page.saturating_add(1);
            }
        } else {
            failure = Some(Errno::ENOMEM);
        }
        if let Some(error) = failure {
            if self.rollback_foreign(vaddr, mapped) {
                let _ = self.vmas.remove(vaddr, len);
                return Err(error);
            }
            if mapped == 0 {
                let _ = self.vmas.remove(vaddr, len);
                return Err(Errno::EIO);
            }
            let prefix_len = mapped.saturating_mul(PAGE_SIZE);
            if self.vmas.remove(vaddr, len).is_err()
                || self
                    .vmas
                    .insert(vaddr, prefix_len, protection, Backing::Anonymous)
                    .is_err()
            {
                crate::arch::halt();
            }
            self.dma.push(DmaMapping {
                start: vaddr,
                len: prefix_len,
                offset,
                buffer,
            });
            return Err(Errno::EIO);
        }
        self.dma.push(DmaMapping {
            start: vaddr,
            len,
            offset,
            buffer,
        });
        self.bump_generation();
        Ok(())
    }

    /// Snapshot and unmap the paged file mappings covering a replacement range.
    ///
    /// This is the destructive half of `map::FILE_REPLACE`, called with the address-space lock
    /// held. Every byte of the range must be a paged file mapping; a hole, an anonymous page, an
    /// initfs slice or an unbacked device segment is refused before anything is touched. The old
    /// segments, including their private copy-on-write leaves, are returned so a failed install
    /// can restore them. The TLB completions are returned to be finished after the lock is
    /// released.
    pub(crate) fn begin_file_replace(
        &mut self,
        start: u64,
        len: u64,
    ) -> Result<(Vec<SavedFileMapping>, Vec<UnmapDeferred>), Errno> {
        let end = start.checked_add(len).ok_or(Errno::EINVAL)?;
        if len == 0
            || !start.is_multiple_of(PAGE_SIZE)
            || !len.is_multiple_of(PAGE_SIZE)
            || !(USER_MIN..USER_END).contains(&start)
            || end > USER_END
        {
            return Err(Errno::EINVAL);
        }
        let mut saved = Vec::new();
        // Reserve every preparation vector before the destructive step. An allocator failure
        // here leaves the old mapping untouched.
        saved
            .try_reserve(self.vmas.len())
            .map_err(|_| Errno::ENOMEM)?;
        for vma in self.vmas.iter() {
            if vma.end() <= start || vma.start() >= end {
                continue;
            }
            let segment_start = vma.start().max(start);
            let segment_end = vma.end().min(end);
            if vma.backing() != Backing::Anonymous {
                return Err(Errno::EINVAL);
            }
            let mapping = self
                .objects
                .iter()
                .find(|mapping| {
                    mapping.start <= segment_start
                        && segment_start < mapping.start.saturating_add(mapping.len)
                })
                .ok_or(Errno::EINVAL)?;
            if segment_end > mapping.start.saturating_add(mapping.len)
                || !mapping.object.is_paged()
                || mapping.shared
            {
                return Err(Errno::EINVAL);
            }
            let (inherit, identity) = self
                .inherit
                .iter()
                .rev()
                .find(|range| range.contains(segment_start))
                .map_or((MapInherit::Inherit, InheritIdentity::default()), |range| {
                    (range.mode, range.identity)
                });
            let relative = segment_start
                .checked_sub(mapping.start)
                .ok_or(Errno::EINVAL)?;
            let offset = mapping
                .offset
                .checked_add(relative)
                .ok_or(Errno::EOVERFLOW)?;
            let segment_len = segment_end
                .checked_sub(segment_start)
                .ok_or(Errno::EINVAL)?;
            saved.push(SavedFileMapping {
                id: mapping.id,
                start: segment_start,
                len: segment_len,
                offset,
                prot: vma.prot(),
                max_prot: vma.max_prot(),
                object: Arc::clone(&mapping.object),
                grant: mapping.grant.clone(),
                text_hold: mapping.text_hold.clone(),
                shared: mapping.shared,
                inherit,
                identity,
                pages: Vec::new(),
            });
        }
        if saved.is_empty() {
            return Err(Errno::EINVAL);
        }
        let mut cursor = start;
        for segment in &saved {
            if segment.start != cursor {
                return Err(Errno::EINVAL);
            }
            cursor = cursor.checked_add(segment.len).ok_or(Errno::EOVERFLOW)?;
        }
        if cursor != end {
            return Err(Errno::EINVAL);
        }
        let mut deferred = Vec::new();
        deferred
            .try_reserve(saved.len())
            .map_err(|_| Errno::ENOMEM)?;
        for segment in &mut saved {
            segment.pages = self.snapshot_file_pages(segment.start, segment.len)?;
        }
        for (index, segment) in saved.iter().enumerate() {
            match self.unmap(segment.start, segment.len) {
                Ok(work) => deferred.push(work),
                Err(error) => {
                    self.restore_file_mappings(saved.get(..index).unwrap_or(&[]));
                    for work in deferred {
                        let _ = work.flush_without_release();
                    }
                    return Err(error);
                }
            }
        }
        Ok((saved, deferred))
    }

    /// Snapshot the present leaves of one file segment before it is unmapped.
    ///
    /// Private copy-on-write pages are not represented by the object grant, so the physical frame
    /// and the exact leaf flags are the only way a failed install can put the old view back.
    fn snapshot_file_pages(&mut self, start: u64, len: u64) -> Result<Vec<SavedFilePage>, Errno> {
        let pages = pages_in(len)?;
        let count = usize::try_from(pages).map_err(|_| Errno::ENOMEM)?;
        let mut saved = Vec::new();
        saved.try_reserve(count).map_err(|_| Errno::ENOMEM)?;
        let mut mapper = self.aspace.mapper().map_err(map_errno)?;
        let mut page = 0u64;
        while page < pages {
            let offset = page.saturating_mul(PAGE_SIZE);
            let address = start.checked_add(offset).ok_or(Errno::EINVAL)?;
            let virt = VirtAddr::new(address).ok_or(Errno::EINVAL)?;
            if let Some((physical, flags, _)) = mapper.translate(virt) {
                saved.push(SavedFilePage {
                    offset,
                    physical: physical.0,
                    flags,
                });
            }
            page = page.saturating_add(1);
        }
        Ok(saved)
    }

    /// Restore the file mappings saved by [`Self::begin_file_replace`].
    ///
    /// Called only after the new install failed and its own partial VMA was rolled back. The
    /// original object side record and every present leaf are recreated, so private copy-on-write
    /// bytes are not replaced by the object page. A restore that cannot allocate leaves an
    /// explicit kernel error; it is not reported as a successful replacement.
    pub(crate) fn restore_file_mappings(&mut self, saved: &[SavedFileMapping]) {
        if self.objects.try_reserve(saved.len()).is_err() {
            crate::kprintln!("file-replace: restore object reservation failed");
            return;
        }
        for segment in saved {
            if self
                .vmas
                .insert_with_max(
                    segment.start,
                    segment.len,
                    segment.prot,
                    segment.max_prot,
                    Backing::Anonymous,
                )
                .is_err()
            {
                crate::kprintln!(
                    "file-replace: restore vma failed start={:#x} len={:#x}",
                    segment.start,
                    segment.len
                );
                continue;
            }
            self.insert_object(ObjectMapping {
                id: segment.id,
                start: segment.start,
                len: segment.len,
                offset: segment.offset,
                object: Arc::clone(&segment.object),
                grant: segment.grant.clone(),
                text_hold: segment.text_hold.clone(),
                shared: segment.shared,
                next_file_fault: 0,
            });
            segment.object.add_client_ref();
            match self.aspace.mapper() {
                Ok(mut mapper) => {
                    for page in &segment.pages {
                        let Some(virt) = VirtAddr::new(segment.start.saturating_add(page.offset))
                        else {
                            crate::kprintln!(
                                "file-replace: restore leaf address start={:#x} offset={:#x}",
                                segment.start,
                                page.offset
                            );
                            continue;
                        };
                        if map_user_page(
                            &mut mapper,
                            virt,
                            PhysAddr(page.physical),
                            segment.prot,
                            page.flags,
                        )
                        .is_err()
                        {
                            crate::kprintln!(
                                "file-replace: restore leaf failed start={:#x} offset={:#x}",
                                segment.start,
                                page.offset
                            );
                        }
                    }
                }
                Err(_) => crate::kprintln!(
                    "file-replace: restore mapper unavailable start={:#x}",
                    segment.start
                ),
            }
            self.set_inherit(
                segment.start,
                segment.len,
                segment.inherit,
                segment.identity,
            );
        }
        self.bump_generation();
    }

    fn reserve_unmap_storage(
        &mut self,
        start: u64,
        len: u64,
        pages: u64,
        to_free: &mut Vec<u64>,
    ) -> Result<(), Errno> {
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        self.vmas.prepare_remove(start, len).map_err(vma_errno)?;
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        self.objects.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        self.inherit.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        self.mmio.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        self.dma.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        let slots = usize::try_from(pages).map_err(|_| Errno::ENOMEM)?;
        to_free
            .try_reserve_exact(slots)
            .map_err(|_| Errno::ENOMEM)?;
        Ok(())
    }

    pub fn unmap(&mut self, start: u64, len: u64) -> Result<UnmapDeferred, Errno> {
        if len == 0 || !start.is_multiple_of(PAGE_SIZE) || !len.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        if overlaps_capture_window(start, len) {
            // The window is kernel-owned; a user unmap would free capture frames the IPC layer
            // still owns and could recycle them under a live server.
            return Err(Errno::EINVAL);
        }
        if !self.vmas.is_fully_mapped(start, len) {
            return Err(Errno::EINVAL);
        }
        let pages = pages_in(len)?;
        // Defer owned frames, writable runs and overlapping object references
        // until remote TLB acknowledgement. Never reserve for absent pages.
        let mut to_free: Vec<u64> = Vec::new();
        let mut writes = DeferredWrites::default();
        let mut mappings = Vec::new();
        let end = start.checked_add(len).ok_or(Errno::EINVAL)?;
        let first = self
            .objects
            .partition_point(|m| m.start.saturating_add(m.len) <= start);
        let last = self.objects.partition_point(|m| m.start < end);
        let overlap = self.objects.get(first..last).ok_or(Errno::EINVAL)?;
        mappings
            .try_reserve_exact(overlap.len())
            .map_err(|_| Errno::ENOMEM)?;
        mappings.extend_from_slice(overlap);
        let pending_tables = {
            // First pass: prove every page is present or backed by an unfaulted pager page before
            // changing any PTE. A rejected unmap therefore leaves the whole range untouched, as
            // the previous owned-work list did, without allocating per page.
            {
                let mut mapper = self.aspace.mapper().map_err(map_errno)?;
                let mut page = 0u64;
                while page < pages {
                    let Some(virt) =
                        VirtAddr::new(start.saturating_add(page.saturating_mul(PAGE_SIZE)))
                    else {
                        return Err(Errno::EINVAL);
                    };
                    let translated = mapper.translate_checked(virt).map_err(map_errno)?;
                    if let Some((_, flags, _)) = translated {
                        if flags.is_writable() {
                            writes.record(&mappings, virt.data())?;
                        }
                    } else {
                        // A pager-backed page that was never faulted has no PTE yet; it is still
                        // part of the VMA and must be dropped with the range (C18). An unbacked
                        // anonymous reservation is likewise part of the VMA with no page to free.
                        let pager_page = self.objects.iter().any(|mapping| {
                            mapping.contains(virt.data()) && mapping.object.is_paged()
                        });
                        let reservation = self
                            .vmas
                            .find(virt.data())
                            .is_some_and(|vma| vma.backing() == Backing::Anonymous);
                        if !pager_page && !reservation {
                            return Err(Errno::EINVAL);
                        }
                    }
                    page = page.saturating_add(1);
                }
            }
            // Reserve every retirement collection and side-table split before the first
            // detachment or PTE mutation. Allocation failure therefore leaves the mapping owner,
            // table tree and payload untouched and reports ENOMEM.
            self.reserve_unmap_storage(start, len, pages, &mut to_free)?;
            // Bind ownership to this root incarnation and range before the first detach.
            let mut owner = match table_retire::RemovalOwner::begin(&self.aspace, start, len) {
                Some(owner) => owner,
                None => return Err(Errno::ENOMEM),
            };
            // Second pass: recompute the ownership of each present page and unmap it. Absent
            // pages were proved pager-backed or anonymous reservations above, so they are
            // skipped.
            let mut page = 0u64;
            while page < pages {
                let Some(virt) =
                    VirtAddr::new(start.saturating_add(page.saturating_mul(PAGE_SIZE)))
                else {
                    let tables = owner.abandon();
                    table_retire::quarantine_unmap(to_free, mappings, tables);
                    return Err(Errno::EINVAL);
                };
                let translated = match self.aspace.mapper() {
                    Ok(mut mapper) => match mapper.translate_checked(virt) {
                        Ok(translated) => translated,
                        Err(error) => {
                            let tables = owner.abandon();
                            table_retire::quarantine_unmap(to_free, mappings, tables);
                            return Err(map_errno(error));
                        }
                    },
                    Err(error) => {
                        let tables = owner.abandon();
                        table_retire::quarantine_unmap(to_free, mappings, tables);
                        return Err(map_errno(error));
                    }
                };
                let Some((physical, _, _)) = translated else {
                    page = page.saturating_add(1);
                    continue;
                };
                let Some(vma) = self.vmas.find(virt.data()) else {
                    let tables = owner.abandon();
                    table_retire::quarantine_unmap(to_free, mappings, tables);
                    return Err(Errno::EINVAL);
                };
                let in_device_range = address_in_device_range(virt.data(), &self.mmio, &self.dma);
                let private =
                    !in_device_range && private_frame(vma, &self.objects, virt.data(), physical.0);
                let owns = private && page_owned(vma, &self.objects, virt.data(), physical.0);
                let shared = private && frame::is_shared(frame::PhysAddr(physical.0));
                if let Err(error) = owner.unmap_page(&mut self.aspace, virt) {
                    // The leaves removed before this failure are unreachable locally; retain
                    // every collected data/table frame in quarantine rather than losing or
                    // prematurely recycling ownership on the error path.
                    let tables = owner.abandon();
                    table_retire::quarantine_unmap(to_free, mappings, tables);
                    return Err(map_errno(error));
                }
                if (owns || shared)
                    && !table_retire::frame_retained_by_quarantine(frame::PhysAddr(physical.0))
                {
                    to_free.push(physical.0);
                }
                page = page.saturating_add(1);
            }
            match owner.seal() {
                Some(pending) => pending,
                None => {
                    table_retire::quarantine_unmap(
                        to_free,
                        mappings,
                        table_retire::QuarantinedTables::empty(),
                    );
                    return Err(Errno::ENOMEM);
                }
            }
        };
        let post_mutation_guard = TEST_POST_MUTATION_GUARD_ARMED.swap(false, Ordering::AcqRel);
        if post_mutation_guard {
            crate::memory::heap::test_arm_allocation_count();
        }
        let removed = match self.vmas.remove(start, len) {
            Ok(removed) => removed,
            Err(error) => {
                if post_mutation_guard {
                    TEST_LAST_POST_MUTATION_ALLOCATIONS.store(
                        crate::memory::heap::test_disarm_allocation_count(),
                        Ordering::Release,
                    );
                }
                let tables = pending_tables.abandon();
                table_retire::quarantine_unmap(to_free, mappings, tables);
                return Err(vma_errno(error));
            }
        };
        let objects = self.remove_object_range(start, len);
        let inherit = self.remove_inherit_range(start, len);
        let mmio = self.remove_mmio_range(start, len);
        let dma = self.remove_dma_range(start, len);
        if post_mutation_guard {
            TEST_LAST_POST_MUTATION_ALLOCATIONS.store(
                crate::memory::heap::test_disarm_allocation_count(),
                Ordering::Release,
            );
        }
        if trace_s906() {
            crate::kprintln!(
                "s906: unmap pages={pages} vma={removed} frames={} objects={} inherit={} mmio={} dma={}",
                to_free.len(),
                u8::from(objects),
                u8::from(inherit),
                u8::from(mmio),
                u8::from(dma)
            );
        }
        if trace_s931() {
            crate::kprintln!(
                "s931: unmap pages={pages} vma={removed} frames={} temp-vectors=1",
                to_free.len()
            );
        }
        self.bump_generation();
        // The caller drops the address-space mutex before `finish`; waiting for a remote TLB
        // acknowledgement under that mutex can starve an aarch64 peer that is blocked on it.
        Ok(UnmapDeferred {
            frames: Some(to_free),
            mappings: Some(mappings),
            writes: Some(writes),
            pending_tables: Some(pending_tables),
        })
    }

    /// Change protections over a fully mapped range.
    pub fn protect(
        &mut self,
        start: u64,
        len: u64,
        new_prot: u8,
    ) -> Result<ProtectDeferred, Errno> {
        if len == 0 || !start.is_multiple_of(PAGE_SIZE) || !len.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        if overlaps_capture_window(start, len) {
            return Err(Errno::EINVAL);
        }
        if self.overlaps_mmio(start, len) {
            // Device windows carry cache attributes and rights semantics that `protect` must
            // not silently change.
            return Err(Errno::EINVAL);
        }
        if new_prot & !(prot::MASK as u8) != 0
            || (new_prot & (prot::WRITE as u8) != 0 && new_prot & (prot::EXEC as u8) != 0)
        {
            return Err(Errno::EINVAL);
        }
        if !self.vmas.is_fully_mapped(start, len) {
            return Err(Errno::ENOMEM);
        }
        // The ceiling check runs before any page-table change: a denial must leave the whole
        // mapping, including a partial or multi-VMA range, untouched (NetBSD
        // `uvm_map_protect` first pass).
        self.vmas
            .check_protect(start, len, new_prot)
            .map_err(vma_errno)?;
        let pages = pages_in(len)?;
        let trace = trace_s931();
        let mut find_probes = 0usize;
        let root = self.root().0;
        let Some(lease) = ROOT_LIFECYCLE.lease_root(root, self.root_incarnation()) else {
            return Err(Errno::ENOMEM);
        };
        let end = start.checked_add(len).ok_or(Errno::EINVAL)?;
        let mut covered = PAGER_REVOCATIONS
            .lock()
            .iter()
            .find(|pending| pending.root == root)
            .map(|pending| {
                pending
                    .entries
                    .iter()
                    .filter(|entry| (start..end).contains(&entry.address))
                    .map(|entry| (entry.id, entry.address))
                    .collect()
            })
            .unwrap_or_default();
        let mut revoked = Vec::new();
        {
            let mut mapper = self.aspace.mapper().map_err(map_errno)?;
            // First pass: validate every page before changing any PTE, without planning a page
            // vector. This is the NetBSD `uvm_map_protect` ceiling-first shape; the initfs and
            // pager checks are Raven's page-level invariants.
            let mut page = 0u64;
            while page < pages {
                let Some(virt) =
                    VirtAddr::new(start.saturating_add(page.saturating_mul(PAGE_SIZE)))
                else {
                    return Err(Errno::EINVAL);
                };
                let vma = self.vmas.find(virt.data()).ok_or(Errno::ENOMEM)?;
                // Initfs pages are an immutable source image. A mapping may start writable
                // (private COW), but PROTECT must never turn a read-only initfs mapping into a
                // writable-in-place one: that would bypass the COW copy and expose the archive.
                if vma.prot() & (prot::WRITE as u8) == 0
                    && new_prot & (prot::WRITE as u8) != 0
                    && matches!(vma.backing(), Backing::Initfs { .. })
                {
                    return Err(Errno::EACCES);
                }
                if mapper.translate(virt).is_none()
                    && vma.backing() != Backing::Anonymous
                    && !self
                        .objects
                        .iter()
                        .any(|mapping| mapping.contains(virt.data()) && mapping.object.is_paged())
                {
                    return Err(Errno::ENOMEM);
                }
                page = page.saturating_add(1);
            }
            // Second pass: apply one page at a time. Absent pager pages and anonymous
            // reservations were proved above and are skipped; the VMA tree is changed after the
            // page-table walk succeeds.
            let mut page = 0u64;
            while page < pages {
                let Some(virt) =
                    VirtAddr::new(start.saturating_add(page.saturating_mul(PAGE_SIZE)))
                else {
                    return Err(Errno::EINVAL);
                };
                let vma = if trace {
                    let (vma, examined) = self.vmas.find_examined(virt.data());
                    find_probes = find_probes.saturating_add(examined);
                    vma.ok_or(Errno::ENOMEM)?
                } else {
                    self.vmas.find(virt.data()).ok_or(Errno::ENOMEM)?
                };
                let Some((physical, previous, _)) = mapper.translate(virt) else {
                    page = page.saturating_add(1);
                    continue;
                };
                let writable_now = new_prot & (prot::WRITE as u8) != 0
                    && private_frame(vma, &self.objects, virt.data(), physical.0)
                    && !frame::is_shared(frame::PhysAddr(physical.0));
                let flags = leaf_flags(new_prot, writable_now);
                if vma.prot() & prot::EXEC as u8 == 0 {
                    publish_executable(physical, new_prot);
                }
                if let Err(error) = mapper.protect(virt, flags) {
                    record_pager_revocations(root, revoked, &mut covered);
                    return Err(map_errno(error));
                }
                if previous.is_writable() && !writable_now {
                    let index = self
                        .objects
                        .partition_point(|m| m.start.saturating_add(m.len) <= virt.data());
                    if let Some(mapping) = self.objects.get(index).filter(|mapping| {
                        mapping.contains(virt.data()) && mapping.shared && mapping.object.is_paged()
                    }) {
                        let object_page = mapping
                            .offset
                            .saturating_add(virt.data().saturating_sub(mapping.start))
                            / PAGE_SIZE;
                        revoked.push((virt.data(), Arc::clone(&mapping.object), object_page));
                    }
                }
                page = page.saturating_add(1);
            }
        }
        record_pager_revocations(root, revoked, &mut covered);
        let stats = self.vmas.protect(start, len, new_prot).map_err(vma_errno)?;
        if trace {
            crate::kprintln!(
                "s931: protect pages={pages} entries={} planned={} reserved={} temp-bytes={} find-probes={find_probes}",
                stats.examined,
                stats.planned,
                stats.reserved,
                stats.reserved.saturating_mul(core::mem::size_of::<Vma>())
            );
        }
        self.bump_generation();
        Ok(ProtectDeferred {
            start,
            len,
            root,
            covered,
            _lease: lease,
        })
    }

    /// Handle a user page fault at `cr2`.
    ///
    /// A resolved COW fault returns `Ok(())`; a pager-backed absent page returns a `PagerFault`
    /// token so the caller can drop the address-space lock before the PageIn wait (C18).
    ///
    /// This entry point issues the deferred shootdown before returning. The page-fault path calls
    /// [`Self::resolve_fault`] instead and flushes after it drops the address-space lock: a
    /// sibling thread that spins on that lock with interrupts masked could never take the SGI.
    #[cfg(target_arch = "x86_64")] // The address-space selftest is the only lock-free caller.
    pub fn handle_fault(
        &mut self,
        cr2: u64,
        access: raven_pager::FaultAccess,
    ) -> Result<(), FaultError> {
        if let Some((start, len)) = self.resolve_fault(cr2, access)?.0 {
            let root = self.root().0;
            let _ = crate::sched::smp::shootdown::flush_range_for_root(root, start, len);
        }
        Ok(())
    }

    /// Resolve a user page fault, returning the range whose remote shootdown must be issued
    /// after the address-space lock is released, plus whether this resolution installed or made
    /// accessible a page (a minor page fault) rather than only retiring a stale translation.
    pub fn resolve_fault(
        &mut self,
        cr2: u64,
        access: raven_pager::FaultAccess,
    ) -> Result<(Option<(u64, u64)>, bool), FaultError> {
        let write = access == raven_pager::FaultAccess::Write;
        if !(USER_MIN..USER_END).contains(&cr2) {
            return Err(FaultError::Errno(Errno::EFAULT));
        }
        let Some(vma) = self.vmas.find(cr2) else {
            return Err(FaultError::Errno(Errno::EFAULT));
        };
        let writable_vma = vma.prot() & (prot::WRITE as u8) != 0;
        if let Some(mapping) = self
            .objects
            .iter()
            .find(|mapping| mapping.contains(cr2))
            .cloned()
            && mapping.object.is_paged()
        {
            // Check before initiating I/O and again when installing the reply.
            let required = match access {
                raven_pager::FaultAccess::Read => prot::READ,
                raven_pager::FaultAccess::Write => prot::WRITE,
                raven_pager::FaultAccess::Execute => prot::EXEC,
            };
            if vma.prot() & required as u8 == 0 {
                return Err(FaultError::Errno(Errno::EFAULT));
            }
            let object_page = mapping
                .offset
                .saturating_add(cr2.saturating_sub(mapping.start))
                / PAGE_SIZE;
            match mapping.object.page_state(object_page) {
                Some(PageState::Present | PageState::Dirty | PageState::Writing) => {
                    // A read fault, or any fault on a shared mapping, only needs the object
                    // frame in the PTE. Shared writeback marks the page dirty when it maps it
                    // writable.
                    if !write || mapping.shared {
                        return self
                            .map_pager_page(
                                cr2,
                                write,
                                mapping.object.id(),
                                object_page,
                                u64::from(self.space_id),
                                mapping.id,
                                access,
                            )
                            .map(|range| (range, true))
                            .map_err(FaultError::Errno);
                    }
                    let pte = {
                        let virt = VirtAddr::new(cr2 & !(PAGE_SIZE - 1))
                            .ok_or(FaultError::Errno(Errno::EFAULT))?;
                        self.aspace
                            .mapper()
                            .ok()
                            .and_then(|mut mapper| mapper.translate(virt))
                    };
                    if pte.is_some_and(|(_, flags, _)| flags.is_writable()) {
                        // A protect() callback may make an already-private COW page writable
                        // again. Remapping the object frame here would discard the private copy.
                        return Ok((None, false));
                    }
                    if pte.is_none() {
                        // Another window populated the backing after this mapping was
                        // installed. Enter its resident frame read-only, then retry the
                        // store through the private COW path below.
                        return self
                            .map_pager_page(
                                cr2,
                                write,
                                mapping.object.id(),
                                object_page,
                                u64::from(self.space_id),
                                mapping.id,
                                raven_pager::FaultAccess::Write,
                            )
                            .map(|range| (range, true))
                            .map_err(FaultError::Errno);
                    }
                    // A write to a private pager page must COW the present frame below.
                }
                Some(PageState::Failed | PageState::Absent | PageState::InFlight) | None => {
                    // A terminal pager failure re-enters the pager service so the arch fault
                    // handler publishes BUS_OBJ instead of a generic protection fault.
                    let fault_page = cr2 & !(PAGE_SIZE - 1);
                    // FreeBSD vm_fault_readahead: require a demand miss at
                    // the first page after the last supplied run. The first
                    // fault, a jump, and a write fault are all narrow.
                    let forward = if mapping.grant.is_some()
                        && !write
                        && fault_page == mapping.next_file_fault
                    {
                        let end = vma.end().min(mapping.start.saturating_add(mapping.len));
                        ((end.saturating_sub(fault_page) / PAGE_SIZE)
                            .min(u64::from(raven_pager::managed::MAX_FILL_PAGES)))
                            as u8
                    } else {
                        1
                    };
                    return Err(FaultError::Pager(PagerFault {
                        object: Arc::downgrade(&mapping.object),
                        page: object_page,
                        cr2,
                        write,
                        space: u64::from(self.space_id),
                        mapping: mapping.id,
                        access,
                        forward,
                    }));
                }
            }
        }
        let page = cr2 & !(PAGE_SIZE - 1);
        let virt = VirtAddr::new(page).ok_or(FaultError::Errno(Errno::EFAULT))?;
        let leaf = {
            let mut probe = self.aspace.mapper().map_err(map_errno)?;
            probe.translate(virt)
        };
        let Some((physical, leaf, _)) = leaf else {
            // A non-resident page of an unbacked anonymous VMA takes the zero-fill fault:
            // NetBSD `sys/uvm/uvm_fault.c::uvmfault_anonget`. A read needs READ, a write needs
            // WRITE, and a zero-protection guard stays inaccessible.
            if vma.backing() != Backing::Anonymous
                || self.objects.iter().any(|mapping| mapping.contains(cr2))
            {
                return Err(FaultError::Errno(Errno::EFAULT));
            }
            if (write && !writable_vma) || (!write && vma.prot() & (prot::READ as u8) == 0) {
                return Err(FaultError::Errno(Errno::EFAULT));
            }
            let Some(new_frame) = frame::alloc_zeroed_frame() else {
                return Err(FaultError::Errno(Errno::ENOMEM));
            };
            let flags = leaf_flags(vma.prot(), writable_vma);
            let mut mapper = self.aspace.mapper().map_err(map_errno)?;
            if let Err(error) =
                map_user_page(&mut mapper, virt, PhysAddr(new_frame.0), vma.prot(), flags)
            {
                let _ = frame::free_frame(new_frame);
                return Err(FaultError::Errno(map_errno(error)));
            }
            self.bump_generation();
            return Ok((Some((page, PAGE_SIZE)), true));
        };
        if !writable_vma {
            return Err(FaultError::Errno(Errno::EFAULT));
        }
        if leaf.is_writable() {
            // The leaf already grants this access, so the fault cannot be a permission
            // violation: this CPU holds a translation the page table no longer describes.
            // Invalidate the entry on every CPU that can run this address space and let the
            // faulting instruction retry, exactly as NetBSD `uvm_fault` returns to the retry
            // loop when the pmap already satisfies the access and FreeBSD `vm_fault` returns
            // `0` for an already-mapped page.
            self.bump_generation();
            return Ok((Some((page, PAGE_SIZE)), false));
        }
        let private = private_frame(vma, &self.objects, cr2, physical.0);
        let shared = private && frame::is_shared(frame::PhysAddr(physical.0));
        let mut mapper = self.aspace.mapper().map_err(map_errno)?;
        if private && !shared {
            let flags = leaf_flags(vma.prot(), true);
            let result = mapper.protect(virt, flags).map_err(map_errno);
            result.map_err(FaultError::Errno)?;
            self.bump_generation();
            return Ok((Some((page, PAGE_SIZE)), true));
        }
        // Copy-on-write: the faulting page points into the initfs, the memory object, or a
        // frame still shared with a forked child.
        let Some(new_frame) = frame::alloc_zeroed_frame() else {
            return Err(FaultError::Errno(Errno::ENOMEM));
        };
        let source = frame::phys_to_virt(frame::PhysAddr(physical.0));
        let destination = frame::phys_to_virt(new_frame);
        if source.is_null() || destination.is_null() {
            let _ = frame::free_frame(new_frame);
            return Err(FaultError::Errno(Errno::EFAULT));
        }
        // SAFETY: both pointers refer to whole 4 KiB frames; the source belongs to the initfs or
        // memory object and the destination is a fresh frame.
        unsafe {
            core::ptr::copy_nonoverlapping(source, destination, PAGE_SIZE as usize);
        }
        if mapper.unmap(virt).is_err() {
            let _ = frame::free_frame(new_frame);
            return Err(FaultError::Errno(Errno::EFAULT));
        }
        let flags = leaf_flags(vma.prot(), true);
        if mapper
            .map(virt, PhysAddr(new_frame.0), flags, PageSize::Size4K)
            .is_err()
        {
            let _ = frame::free_frame(new_frame);
            return Err(FaultError::Errno(Errno::EFAULT));
        }
        if shared {
            frame::release_shared(frame::PhysAddr(physical.0));
        }
        self.bump_generation();
        Ok((Some((page, PAGE_SIZE)), true))
    }

    /// Map a supplied pager page into the faulting address space.
    ///
    /// Returns the range whose remote shootdown must be issued after the address-space lock is
    /// released.
    #[allow(clippy::too_many_arguments)]
    pub fn map_pager_page(
        &mut self,
        cr2: u64,
        write: bool,
        expected_object: u64,
        expected_page: u64,
        expected_space: u64,
        expected_mapping: u64,
        access: raven_pager::FaultAccess,
    ) -> Result<Option<(u64, u64)>, Errno> {
        let mapping = self
            .objects
            .iter()
            .find(|mapping| mapping.contains(cr2))
            .cloned()
            .ok_or(Errno::EFAULT)?;
        let object_page = mapping
            .offset
            .saturating_add(cr2.saturating_sub(mapping.start))
            / PAGE_SIZE;
        // A PageIn may have completed before a shrink dropped this leaf.
        // Do not reinstall it while other address spaces are being revoked.
        if mapping.grant.is_some()
            && object_page >= mapping.object.content_size().div_ceil(PAGE_SIZE)
        {
            return Err(Errno::ENXIO);
        }
        let physical = mapping.object.frame_at(object_page).ok_or(Errno::ENOENT)?;
        let vma = self.vmas.find(cr2).ok_or(Errno::EFAULT)?;
        let virt = VirtAddr::new(cr2 & !(PAGE_SIZE - 1)).ok_or(Errno::EFAULT)?;
        let mut mapper = self.aspace.mapper().map_err(map_errno)?;
        let previous = mapper.translate(virt);
        // VF-13/vm-fault-token: a delayed completion may only edit the exact address-space
        // mapping that issued the fault, and only with the access that fault requested. A newer
        // private frame at the VA is the COW copy of a store that completed while the pager
        // request was in flight; replacing it would discard that store. A different mapping at
        // the VA makes the completion stale, so the next fault classifies the current view.
        // A protection downgrade is a permission failure, never a wider leaf.
        // The object identity is part of the stale check even when the mapping id survived a
        // range edit.
        if mapping.object.id() != expected_object {
            return Ok(None);
        }
        let view = raven_pager::MappingView {
            space: u64::from(self.space_id),
            mapping: mapping.id,
            page: object_page,
            readable: vma.prot() & (prot::READ as u8) != 0,
            writable: vma.prot() & (prot::WRITE as u8) != 0,
            executable: vma.prot() & (prot::EXEC as u8) != 0,
        };
        let token = raven_pager::FaultToken {
            space: expected_space,
            mapping: expected_mapping,
            page: expected_page,
            access,
        };
        match raven_pager::token_action(
            token,
            view,
            mapping.shared,
            previous.map(|(frame, _, _)| frame.0),
            physical,
        ) {
            raven_pager::CompletionAction::Install => {}
            raven_pager::CompletionAction::KeepPrivate | raven_pager::CompletionAction::Stale => {
                return Ok(None);
            }
            raven_pager::CompletionAction::PermissionDenied => return Err(Errno::EFAULT),
        }
        let was_writable = previous.is_some_and(|(_, flags, _)| flags.is_writable());
        // A joined read may finish after a store to this same mapping.
        // Preserve the newer writable leaf and its existing alias count.
        let writable = mapping.shared
            && vma.prot() & (prot::WRITE as u8) != 0
            && (mapping.grant.is_none() || write || was_writable);
        let flags = leaf_flags(vma.prot(), writable);
        publish_executable(PhysAddr(physical), vma.prot());
        match previous {
            Some((current, _, _)) if current.0 == physical => {
                mapper.protect(virt, flags).map_err(map_errno)?;
            }
            Some(_) => {
                let _ = mapper.unmap(virt);
                map_user_page(&mut mapper, virt, PhysAddr(physical), vma.prot(), flags)
                    .map_err(map_errno)?;
            }
            None => {
                map_user_page(&mut mapper, virt, PhysAddr(physical), vma.prot(), flags)
                    .map_err(map_errno)?;
            }
        }
        if mapping.grant.is_some() {
            trace_file_leaf(
                self.space_id,
                mapping.object.id(),
                object_page,
                physical,
                vma.prot(),
                virt.data(),
            );
        }
        if mapping.shared {
            if was_writable && !writable {
                mapping.object.writable_alias_unmapped(object_page);
            } else if !was_writable && writable {
                // A fault re-armed write access after a writeback revoked it; from now on a
                // store can pass through this PTE without another fault.
                mapping.object.writable_alias_mapped(object_page);
            }
        }
        if writable {
            mapping.object.mark_dirty(object_page);
        }
        self.bump_generation();
        Ok(Some((virt.data(), PAGE_SIZE)))
    }

    /// Track sequential demand only after the checked mapping accepted the
    /// faulted page. Neighbors are resident in the object, without PTEs.
    pub(crate) fn note_file_fill(&mut self, mapping: u64, address: u64, pages: u8) {
        if let Some(mapping) = self
            .objects
            .iter_mut()
            .find(|m| m.id == mapping && m.contains(address))
            && mapping.grant.is_some()
        {
            mapping.next_file_fault =
                (address & !(PAGE_SIZE - 1)).saturating_add(u64::from(pages) * PAGE_SIZE);
        }
    }

    /// Whether this address space has a shared writable mapping of `(object, page)`.
    fn has_writable_pager_alias(&self, object_id: u64, page: u64) -> bool {
        self.objects.iter().any(|mapping| {
            if !mapping.shared || mapping.object.id() != object_id {
                return false;
            }
            let first = mapping.offset / PAGE_SIZE;
            let pages = mapping.len / PAGE_SIZE;
            if page < first || page >= first.saturating_add(pages) {
                return false;
            }
            let address = mapping
                .start
                .saturating_add(page.saturating_sub(first).saturating_mul(PAGE_SIZE));
            self.vmas
                .find(address)
                .is_some_and(|vma| vma.prot() & (prot::WRITE as u8) != 0)
        })
    }

    /// Dirty or writing pager pages touched by a range, for PageOut after the address-space lock
    /// is released, plus the virtual range whose revoked write access needs a TLB flush and the
    /// revocations that flush covers.
    ///
    /// Every writable alias of each in-scope page in this address space is made read-only before
    /// the pager reads the frame (FreeBSD `vm_object_page_remove_write` -> `pmap_remove_write`),
    /// so a later store faults and marks the page dirty instead of passing through an existing
    /// writable PTE unseen. The alias is recorded as revocation-pending and only a confirmed
    /// cross-CPU invalidation drops it; an unconfirmed one keeps the page dirty.
    pub fn collect_pager_writeback(&mut self, start: u64, len: u64) -> PagerWriteback {
        let end = start.saturating_add(len);
        let trace = trace_s930();

        // Dirty/alias index keyed by `(object id, page)`. One pass over the mappings collects the
        // in-scope pages; the sorted page vector collapses aliases of the same object page without
        // the old per-page scan of the accumulated target list. FreeBSD
        // `vm_object_page_clean_pass1` marks the resident pages before the flush pass; Raven's
        // dirty state already lives on the object page record, so this index is that pass.
        let mut index: BTreeMap<u64, (Arc<MemObject>, Vec<u64>)> = BTreeMap::new();
        for mapping in &self.objects {
            if !mapping.object.is_paged() || !mapping.shared {
                continue;
            }
            let from = start.max(mapping.start);
            let to = end.min(mapping.start.saturating_add(mapping.len));
            if from >= to {
                continue;
            }
            let first = mapping
                .offset
                .saturating_add(from.saturating_sub(mapping.start))
                / PAGE_SIZE;
            let last = mapping
                .offset
                .saturating_add(to.saturating_sub(1).saturating_sub(mapping.start))
                / PAGE_SIZE;
            let mut page = first;
            while page <= last {
                let state = mapping.object.page_state(page);
                // A page that another caller is already writing is joined only when this
                // address space has a writable alias of it. A read-only alias (the pager server
                // reading the frame) has nothing to write back and must not wait on the very
                // writeback it is serving.
                let join = match state {
                    Some(PageState::Dirty) => true,
                    Some(PageState::Writing) => {
                        self.has_writable_pager_alias(mapping.object.id(), page)
                    }
                    _ => false,
                };
                if join {
                    index
                        .entry(mapping.object.id())
                        .or_insert_with(|| (Arc::clone(&mapping.object), Vec::new()))
                        .1
                        .push(page);
                }
                page = page.saturating_add(1);
            }
        }
        for (_, pages) in index.values_mut() {
            pages.sort_unstable();
            pages.dedup();
        }

        // Alias index: every shared mapping of a target object contributes the target pages it
        // maps, including aliases outside the requested VA range. The page slice is binary
        // searched, so a mapping costs one probe plus the aliases it actually covers.
        let mut aliases: Vec<(u64, Arc<MemObject>, u64, u8)> = Vec::new();
        let mut alias_lookups = 0u64;
        for mapping in &self.objects {
            alias_lookups = alias_lookups.saturating_add(1);
            if !mapping.shared {
                continue;
            }
            let Some((object, pages)) = index.get(&mapping.object.id()) else {
                continue;
            };
            let first = mapping.offset / PAGE_SIZE;
            let last = first.saturating_add(mapping.len / PAGE_SIZE);
            let from = pages.partition_point(|page| *page < first);
            for page in pages.get(from..).unwrap_or(&[]) {
                if *page >= last {
                    break;
                }
                let address = mapping
                    .start
                    .saturating_add(page.saturating_sub(first).saturating_mul(PAGE_SIZE));
                let prot = self.vmas.find(address).map_or(0, |vma| vma.prot());
                aliases.push((address, Arc::clone(object), *page, prot));
            }
        }
        let alias_count = aliases.len();

        let root = self.root().0;
        let mut flush_start = u64::MAX;
        let mut flush_end = 0u64;
        let mut covered: Vec<(u64, u64)> = Vec::new();
        let mut revocation_probes = 0u64;
        // Retry the invalidation of an alias whose earlier flush was not acknowledged. The PTE
        // is already read-only; only the cross-CPU entry is outstanding.
        {
            let table = PAGER_REVOCATIONS.lock();
            if let Some(revocations) = table.iter().find(|revocations| revocations.root == root) {
                for revocation in &revocations.entries {
                    revocation_probes = revocation_probes.saturating_add(1);
                    let targeted = index
                        .get(&revocation.object.id())
                        .is_some_and(|(_, pages)| pages.binary_search(&revocation.page).is_ok());
                    if targeted {
                        covered.push((revocation.id, revocation.address));
                        flush_start = flush_start.min(revocation.address);
                        flush_end = flush_end.max(revocation.address.saturating_add(PAGE_SIZE));
                    }
                }
            }
        }
        let mut newly_revoked: Vec<(u64, Arc<MemObject>, u64)> = Vec::new();
        if let Ok(mut mapper) = self.aspace.mapper() {
            for (address, object, page, prot) in aliases {
                let Some(virt) = VirtAddr::new(address) else {
                    continue;
                };
                let Some((_, flags, _)) = mapper.translate(virt) else {
                    continue;
                };
                if !flags.is_writable() {
                    continue;
                }
                if mapper.protect(virt, leaf_flags(prot, false)).is_ok() {
                    newly_revoked.push((address, Arc::clone(&object), page));
                }
            }
        }
        for (address, _, _) in &newly_revoked {
            flush_start = flush_start.min(*address);
            flush_end = flush_end.max(address.saturating_add(PAGE_SIZE));
        }
        record_pager_revocations(root, newly_revoked, &mut covered);
        let flush = (flush_end > flush_start).then_some((flush_start, flush_end));

        // Object/page order is the bounded batch order the transport walks. It is stable, so a
        // contiguous dirty range reaches the pager as one run.
        let mut targets: Vec<(Arc<MemObject>, u64)> = Vec::new();
        for (object, pages) in index.values() {
            for page in pages {
                targets.push((Arc::clone(object), *page));
            }
        }
        if trace {
            crate::kprintln!(
                "s930: collect dirty={} mappings={} aliases={} alias-lookups={} target-probes=0 revocation-probes={} flush={}",
                targets.len(),
                self.objects.len(),
                alias_count,
                alias_lookups,
                revocation_probes,
                flush.is_some() as u8
            );
        }
        (targets, flush, covered)
    }

    /// Settle the revocations covered by a confirmed flush.
    ///
    /// The covered ids are sorted once and merged with the id-ordered pending list, so a batch is
    /// confirmed in one pass instead of searching the covered vector for every pending entry and
    /// shifting it out. Only the entries observed by the flush are removed; a store that re-armed
    /// an alias while the flush was in flight created a new id and stays pending for the next
    /// sync.
    pub fn confirm_pager_revocations(&mut self, covered: &[(u64, u64)]) {
        Self::confirm_revocations(self.root().0, covered);
    }

    fn confirm_revocations(root: u64, covered: &[(u64, u64)]) {
        if covered.is_empty() {
            return;
        }
        let trace = trace_s930();
        let mut table = PAGER_REVOCATIONS.lock();
        let Some(index) = table
            .iter()
            .position(|revocations| revocations.root == root)
        else {
            return;
        };
        let Some(revocations) = table.get_mut(index) else {
            return;
        };
        let mut observed = covered.to_vec();
        observed.sort_unstable_by_key(|(id, _)| *id);
        let entries = revocations.entries.len();
        let mut probes = u64::try_from(observed.len()).unwrap_or(u64::MAX);
        let mut cursor = 0usize;
        let mut confirmed: Vec<PagerRevocation> = Vec::new();
        revocations.entries.retain(|revocation| {
            probes = probes.saturating_add(1);
            while observed
                .get(cursor)
                .is_some_and(|(id, _)| *id < revocation.id)
            {
                cursor = cursor.saturating_add(1);
                probes = probes.saturating_add(1);
            }
            let matched = observed.get(cursor).is_some_and(|(id, address)| {
                *id == revocation.id && *address == revocation.address
            });
            if matched {
                confirmed.push(PagerRevocation {
                    id: revocation.id,
                    object: Arc::clone(&revocation.object),
                    page: revocation.page,
                    address: revocation.address,
                });
                false
            } else {
                true
            }
        });
        for revocation in &confirmed {
            revocation.object.writable_alias_unmapped(revocation.page);
        }
        if revocations.entries.is_empty() {
            table.remove(index);
        }
        drop(table);
        if trace {
            crate::kprintln!(
                "s930: confirm entries={} covered={} probes={} removed={}",
                entries,
                covered.len(),
                probes,
                confirmed.len()
            );
        }
    }

    /// Total user virtual size, excluding the kernel-owned capture window.
    pub fn virtual_bytes(&self) -> u64 {
        self.vmas
            .iter()
            .filter(|vma| !overlaps_capture_window(vma.start(), vma.len()))
            .fold(0u64, |total, vma| total.saturating_add(vma.len()))
    }

    /// Count the present user pages in this address space.
    ///
    /// Walks the page tables over each VMA, including initfs and memory-object
    /// pages. The kernel-owned capture window is skipped. This is diagnostic and changes no
    /// mapping.
    pub fn mapped_pages(&mut self) -> u64 {
        let Ok(mapper) = self.aspace.mapper() else {
            return 0;
        };
        self.vmas
            .iter()
            .filter(|vma| !overlaps_capture_window(vma.start(), vma.len()))
            .filter_map(|vma| {
                Some(mapper.count_mapped_pages(VirtAddr::new(vma.start())?, vma.len()))
            })
            .sum()
    }

    /// Resident executable bytes that do not come from managed file pages or
    /// directly mapped initfs. This includes anonymous or private copied tails.
    pub(crate) fn exec_resident_rx_bytes(&mut self) -> u64 {
        let Ok(mapper) = self.aspace.mapper() else {
            return 0;
        };
        self.vmas
            .iter()
            .filter(|vma| {
                vma.prot() & prot::EXEC as u8 != 0
                    && vma.backing() == Backing::Anonymous
                    && !self
                        .objects
                        .iter()
                        .any(|mapping| mapping.contains(vma.start()) && mapping.grant.is_some())
            })
            .filter_map(|vma| {
                Some(mapper.count_mapped_pages(VirtAddr::new(vma.start())?, vma.len()))
            })
            .sum::<u64>()
            .saturating_mul(PAGE_SIZE)
    }

    /// Inspect live leaves while the fixture's children are held at their pipe barrier.
    /// IDs correlate frames within one boot without publishing their physical addresses.
    pub(crate) fn trace_exec_residency(&mut self, pid: u64) {
        let Ok(mut mapper) = self.aspace.mapper() else {
            return;
        };
        let mut rx = 0u64;
        let mut cow = 0u64;
        for mapping in self
            .objects
            .iter()
            .filter(|mapping| mapping.grant.is_some())
        {
            let Some(backing) = mapping.object.managed() else {
                continue;
            };
            for offset in (0..mapping.len).step_by(PAGE_SIZE as usize) {
                let Some(address) = mapping.start.checked_add(offset) else {
                    break;
                };
                let Some(vma) = self.vmas.find(address) else {
                    continue;
                };
                let Some((physical, _, _)) =
                    VirtAddr::new(address).and_then(|va| mapper.translate(va))
                else {
                    continue;
                };
                let Some(file_offset) = mapping.offset.checked_add(offset) else {
                    break;
                };
                let page = file_offset / PAGE_SIZE;
                let resident = mapping.object.frame_at(page);
                if vma.prot() & prot::EXEC as u8 != 0 && resident == Some(physical.0) {
                    rx = rx.saturating_add(1);
                    if let Some(slot) = file_frame_slot(physical.0) {
                        crate::log::marker_line(format_args!(
                            "e06-rx: pid={pid} object={} seq={} page={page} frame={slot}",
                            mapping.object.id(),
                            backing.seq
                        ));
                    }
                }
                if !mapping.shared
                    && vma.prot() & prot::WRITE as u8 != 0
                    && resident != Some(physical.0)
                {
                    cow = cow.saturating_add(1);
                }
            }
        }
        crate::log::marker_line(format_args!(
            "e06-resident: pid={pid} rx={rx} private_cow={cow}"
        ));
    }

    /// Pin live object mappings so backing shrink/reclamation cannot free them while deferred
    /// destruction waits for admitted borrowers to finish and restore. Caller holds backing read
    /// exclusion so pin acquisition and containment-ledger transfer are one protected step.
    fn pin_object_mappings(&mut self) -> bool {
        let incarnation = self.root_incarnation();
        if !ROOT_LIFECYCLE.claim_mapping_pin(incarnation) {
            return false;
        }
        if !mapping_pin::try_acquire_all(
            self.objects
                .iter()
                .map(|mapping| mapping.object.borrowed_mapping_pin()),
        ) {
            let _ = ROOT_LIFECYCLE.release_mapping_pin(incarnation);
            return false;
        }
        true
    }

    fn unpin_object_mappings(&mut self) {
        let incarnation = self.root_incarnation();
        if !ROOT_LIFECYCLE.release_mapping_pin(incarnation) {
            return;
        }
        mapping_pin::release_all(
            self.objects
                .iter()
                .map(|mapping| mapping.object.borrowed_mapping_pin()),
        );
    }

    /// Complete destruction of this address space exactly once: publish intent before any data
    /// release, switch an actively releasing CPU away before waiting for its departure, wait
    /// outside all process/address-space locks for admitted borrowers and CPU departure, free data,
    /// then retire the root. Returns false without freeing ownership if pin or switch fails closed.
    fn reclaim(&mut self, switch_to_kernel: bool) -> bool {
        let mut pending_retirement = None;
        self.reclaim_with_retirement(switch_to_kernel, &mut pending_retirement)
    }

    fn reclaim_with_retirement(
        &mut self,
        switch_to_kernel: bool,
        pending_retirement: &mut Option<crate::memory::root_lifecycle::Retirement<'static>>,
    ) -> bool {
        let root = self.aspace.root().0;
        let incarnation = self.aspace.root_incarnation();
        // Publish the actual mapping tree and acquire mapping pins under one backing read.
        // If either fails, register containment protection before the read is released so
        // revocation cannot observe an unpinned gap during ownership transfer.
        {
            let _lifecycle = backing_lifecycle();
            if !self.publish_detached_futex_identity() || !self.pin_object_mappings() {
                self.ensure_containment_protection();
                return false;
            }
            // Pins now cover every retained mapping and remain held through destruction, so the
            // containment ledger can be removed without opening a revoke window.
            clear_containment_protection(incarnation);
        }
        let retirement: Option<crate::memory::root_lifecycle::Retirement<'static>> =
            if let Some(retirement) = pending_retirement.take() {
                Some(retirement)
            } else {
                ROOT_LIFECYCLE.begin_retirement(root, incarnation).ok()
            };
        if switch_to_kernel && !try_activate_kernel_space() {
            // Keep the owner, data, pins and any published marker retained fail-stop. The
            // caller must not release protection while this address space may still be installed.
            *pending_retirement = retirement;
            return false;
        }
        if let Some(retirement) = retirement.as_ref() {
            if retirement.had_borrows() {
                retirement.wait_for_deferred_reclamation();
            }
        } else if ROOT_LIFECYCLE.borrow_count(incarnation) != 0 {
            ROOT_LIFECYCLE.wait_for_deferred_reclamation(incarnation);
        }
        // Wait for any in-progress architectural switch before deciding whether the root is
        // quiescent. A retired root can still be current on a CPU or leased; never release its
        // mapped data, backing owners or table tree while any such reference remains.
        if let Some(retirement) = retirement.as_ref() {
            retirement.wait_for_departure();
        }
        let quiescent = if let Some(retirement) = retirement.as_ref() {
            table_retire::retirement_root_unreferenced(retirement)
        } else {
            ROOT_LIFECYCLE.root_inactive(incarnation)
        };
        if !quiescent {
            if let Some(retirement) = retirement.as_ref() {
                table_retire::quarantine_address_space_root(retirement);
            } else {
                table_retire::quarantine_refused_root(root, incarnation);
            }
            remove_detached_futex_identity(incarnation);
            self.park_quarantine(root, incarnation, retirement, false);
            return true;
        }
        if !self.free_user_frames() {
            if let Some(retirement) = retirement.as_ref() {
                table_retire::quarantine_address_space_root(retirement);
            } else {
                table_retire::quarantine_refused_root(root, incarnation);
            }
            remove_detached_futex_identity(incarnation);
            self.park_quarantine(root, incarnation, retirement, false);
            return true;
        }
        // SAFETY: `reclaim` is called exactly once from `Drop` or `release`; the field is a
        // `ManuallyDrop` so the consumed owner is retired here rather than by a second Drop.
        let aspace = unsafe { core::mem::ManuallyDrop::take(&mut self.aspace) };
        aspace.retire_with(retirement);
        remove_detached_futex_identity(incarnation);
        true
    }

    /// Drop empty vector/VMA storage after active release consumed the inner root owner.
    fn drop_empty_storage(&mut self) {
        self.vmas = Vmas::new(USER_MIN..USER_END);
        drop(core::mem::take(&mut self.objects));
        drop(core::mem::take(&mut self.mmio));
        drop(core::mem::take(&mut self.dma));
        drop(core::mem::take(&mut self.inherit));
    }

    /// Free every data frame owned by this address space and clear the VMA tree.
    ///
    /// Returns false without discarding metadata when any mapping lookup or leaf clear cannot be
    /// proven. Earlier processed leaves are already unmapped and their payload released; the
    /// unresolved tree and remaining payload stay owned by the caller for terminal containment.
    pub fn free_user_frames(&mut self) -> bool {
        let trace = trace_s928();
        let mut share_releases = 0u64;
        let objects = &self.objects;
        let mmio = &self.mmio;
        let dma = &self.dma;
        let Ok(mut mapper) = self.aspace.mapper() else {
            return false;
        };
        for vma in self.vmas.iter().copied() {
            let pages = pages_in(vma.len()).unwrap_or(0);
            let mut page = 0u64;
            while page < pages {
                let address = vma.start().saturating_add(page.saturating_mul(PAGE_SIZE));
                let Some(virt) = VirtAddr::new(address) else {
                    return false;
                };
                let in_device_range = mmio.iter().any(|mapping| mapping.contains(address))
                    || dma.iter().any(|mapping| {
                        address >= mapping.start
                            && address < mapping.start.saturating_add(mapping.len)
                    })
                    || is_capture_address(address);
                let translated = match mapper.translate_checked(virt) {
                    Ok(translated) => translated,
                    Err(_) => return false,
                };
                if let Some((physical, pte_flags, _)) = translated
                    && !in_device_range
                {
                    // Clear the leaf before releasing its payload so interruption cannot leave
                    // a surviving translation to an already-freed private frame.
                    if mapper.unmap(virt).is_err() {
                        return false;
                    }
                    if pte_flags.is_writable()
                        && let Some(mapping) = objects.iter().find(|mapping| {
                            mapping.contains(address) && mapping.object.is_paged() && mapping.shared
                        })
                    {
                        let object_page = mapping
                            .offset
                            .saturating_add(address.saturating_sub(mapping.start))
                            / PAGE_SIZE;
                        mapping.object.writable_alias_unmapped(object_page);
                    }
                    if private_frame(vma, objects, address, physical.0) {
                        let physical = frame::PhysAddr(physical.0);
                        if table_retire::frame_retained_by_quarantine(physical) {
                            // The durable rejection ledger already owns this unresolved frame.
                            // Clearing the leaf ends the virtual translation but must not return
                            // the payload to the allocator.
                        } else if frame::is_shared(physical) {
                            frame::release_shared(physical);
                            share_releases = share_releases.saturating_add(1);
                        } else if page_owned(vma, objects, address, physical.0)
                            && !frame::defer_pinned_free(physical.0)
                            && let Err(error) = frame::free_frame(physical)
                        {
                            let kind = match error {
                                frame::FreeError::TableOwned => {
                                    frame::FrameRejectionKind::TableOwned
                                }
                                frame::FreeError::FaultInjection => {
                                    frame::FrameRejectionKind::RetainedInjected
                                }
                                frame::FreeError::ReleasedUnnormalized => {
                                    frame::FrameRejectionKind::ReleasedUnnormalized
                                }
                                frame::FreeError::OutOfRange | frame::FreeError::DoubleFree => {
                                    frame::FrameRejectionKind::NotAllocated(error)
                                }
                            };
                            let mut rejected = frame::RejectedFrameBatch::new();
                            let _ = rejected.push(physical, kind);
                            table_retire::quarantine_rejected_frames(rejected);
                        }
                    }
                }
                page = page.saturating_add(1);
            }
        }
        if trace && share_releases > 0 {
            crate::kprintln!("s928: teardown share-releases={share_releases} pin-releases=0");
        }
        // The retiring root can no longer run on a peer. Read-only PTEs
        // with deferred invalidations did not drop these alias counts in
        // the frame walk; settle them before releasing the last mappings.
        let revocations = {
            let mut table = PAGER_REVOCATIONS.lock();
            let root = self.root().0;
            table
                .iter()
                .position(|entry| entry.root == root)
                .map(|index| table.remove(index))
        };
        if let Some(revocations) = revocations {
            for entry in revocations.entries {
                entry.object.writable_alias_unmapped(entry.page);
            }
        }
        self.unpin_object_mappings();
        self.vmas = Vmas::new(USER_MIN..USER_END);
        self.objects.clear();
        self.mmio.clear();
        self.dma.clear();
        self.inherit.clear();
        true
    }

    /// Release an address space that is currently active: free its data frames, switch back to the
    /// kernel address space and then free its page tables while running on the kernel stack.
    pub fn release(self) {
        let mut this = core::mem::ManuallyDrop::new(self);
        if !this.reclaim(true) {
            crate::arch::halt();
        }
        this.drop_empty_storage();
    }

    fn rollback_anonymous_frames(
        &mut self,
        vaddr: u64,
        frames: &[frame::PhysAddr],
    ) -> (u64, bool, bool) {
        let mut freed = 0u64;
        let mut incomplete = false;
        let mut unresolved_leaf = false;
        let Ok(mut mapper) = self.aspace.mapper() else {
            for chunk in frames.chunks(frame::FREE_BATCH_CAPACITY) {
                table_retire::quarantine_retained_rollback(chunk);
            }
            let unresolved = !frames.is_empty();
            return (0, unresolved, unresolved);
        };
        let mut safe = [frame::PhysAddr(0); frame::FREE_BATCH_CAPACITY];
        let mut retained = [frame::PhysAddr(0); frame::FREE_BATCH_CAPACITY];
        let mut safe_len = 0usize;
        let mut retained_len = 0usize;
        for (index, physical) in frames.iter().enumerate() {
            let unresolved = match vaddr
                .checked_add((index as u64).saturating_mul(PAGE_SIZE))
                .and_then(VirtAddr::new)
            {
                Some(virt) => match mapper.translate_checked(virt) {
                    Ok(None) => false,
                    Ok(Some((mapped, _, _))) => {
                        mapped.0 == physical.0 && mapper.unmap(virt).is_err()
                    }
                    Err(_) => true,
                },
                None => true,
            };
            if unresolved {
                incomplete = true;
                unresolved_leaf = true;
                if let Some(slot) = retained.get_mut(retained_len) {
                    *slot = *physical;
                    retained_len = retained_len.saturating_add(1);
                }
                if retained_len == frame::FREE_BATCH_CAPACITY {
                    table_retire::quarantine_retained_rollback(
                        retained.get(..retained_len).unwrap_or(&[]),
                    );
                    retained_len = 0;
                }
            } else {
                if let Some(slot) = safe.get_mut(safe_len) {
                    *slot = *physical;
                    safe_len = safe_len.saturating_add(1);
                }
                if safe_len == frame::FREE_BATCH_CAPACITY {
                    let (batch_freed, rejected) =
                        free_recorded_frames(safe.get(..safe_len).unwrap_or(&[]));
                    freed = freed.saturating_add(batch_freed);
                    incomplete |= rejected;
                    safe_len = 0;
                }
            }
        }
        if safe_len > 0 {
            let (batch_freed, rejected) = free_recorded_frames(safe.get(..safe_len).unwrap_or(&[]));
            freed = freed.saturating_add(batch_freed);
            incomplete |= rejected;
        }
        if retained_len > 0 {
            table_retire::quarantine_retained_rollback(retained.get(..retained_len).unwrap_or(&[]));
        }
        (freed, incomplete, unresolved_leaf)
    }

    /// Present leaves in `[vaddr, vaddr + pages * PAGE_SIZE)`; only the S915 trace uses it.
    fn present_pages(&mut self, vaddr: u64, pages: u64) -> u64 {
        let mut present = 0u64;
        if let Ok(mut mapper) = self.aspace.mapper() {
            let mut page = 0u64;
            while page < pages {
                let Some(virt) =
                    VirtAddr::new(vaddr.saturating_add(page.saturating_mul(PAGE_SIZE)))
                else {
                    break;
                };
                if mapper.translate(virt).is_some() {
                    present = present.saturating_add(1);
                }
                page = page.saturating_add(1);
            }
        }
        present
    }

    fn rollback_foreign(&mut self, vaddr: u64, pages: u64) -> bool {
        let Ok(mut mapper) = self.aspace.mapper() else {
            return false;
        };
        let mut page = 0u64;
        while page < pages {
            let Some(virt) = VirtAddr::new(vaddr.saturating_add(page.saturating_mul(PAGE_SIZE)))
            else {
                return false;
            };
            match mapper.translate_checked(virt) {
                Ok(None) => {}
                Ok(Some(_)) => {
                    if mapper.unmap(virt).is_err() {
                        return false;
                    }
                }
                Err(_) => return false,
            }
            page = page.saturating_add(1);
        }
        true
    }

    /// Revoke the PTEs of one managed backing at and beyond `new_size`.
    ///
    /// Full pages past the new EOF lose their leaf; the VMA and grant stay so a later fault
    /// classifies the current EOF and the provider returns the terminal bus error. The partial
    /// page keeps its prefix and its private copy-on-write tail is zeroed.
    /// Reuse normal unmap's acknowledgement, COW release and quarantine rules.
    fn revoke_object_beyond(
        &mut self,
        object_id: u64,
        new_size: u64,
    ) -> Result<Option<UnmapDeferred>, Errno> {
        let first = new_size.div_ceil(PAGE_SIZE);
        let tail = new_size % PAGE_SIZE;
        let mut range_start = u64::MAX;
        let mut range_end = 0u64;
        let mut scope_start = u64::MAX;
        let mut scope_end = 0u64;
        for mapping in self
            .objects
            .iter()
            .filter(|mapping| mapping.object.id() == object_id)
        {
            scope_start = scope_start.min(mapping.start);
            scope_end = scope_end.max(
                mapping
                    .start
                    .saturating_add(mapping.len)
                    .max(mapping.start.saturating_add(PAGE_SIZE)),
            );
        }
        if scope_start == u64::MAX {
            return Ok(None);
        }
        let scope_len = scope_end.saturating_sub(scope_start);
        // Reserve every retirement vector before the first PTE detach. The loop below emits at
        // most one mapping entry per object mapping, one private-tail entry per mapping, and one
        // owned frame per visited full page.
        let mut mapping_count = 0usize;
        let mut max_pages = 0usize;
        for mapping in self
            .objects
            .iter()
            .filter(|mapping| mapping.object.id() == object_id)
        {
            mapping_count = mapping_count.saturating_add(1);
            let map_end = mapping.offset.saturating_add(mapping.len);
            let map_first = mapping.offset / PAGE_SIZE;
            let map_last = map_end.div_ceil(PAGE_SIZE);
            let start_page = map_first.max(first);
            let pages =
                usize::try_from(map_last.saturating_sub(start_page)).map_err(|_| Errno::ENOMEM)?;
            max_pages = max_pages.checked_add(pages).ok_or(Errno::ENOMEM)?;
        }
        let mut frames = Vec::new();
        let mut mappings = Vec::new();
        let mut private_tails: Vec<(u64, usize)> = Vec::new();
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        frames
            .try_reserve_exact(max_pages)
            .map_err(|_| Errno::ENOMEM)?;
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        mappings
            .try_reserve_exact(mapping_count)
            .map_err(|_| Errno::ENOMEM)?;
        if test_retirement_reservation_failure() {
            return Err(Errno::ENOMEM);
        }
        private_tails
            .try_reserve_exact(mapping_count)
            .map_err(|_| Errno::ENOMEM)?;
        let mut owner: Option<table_retire::RemovalOwner> = None;
        for mapping in self
            .objects
            .iter()
            .filter(|mapping| mapping.object.id() == object_id)
        {
            let map_end = mapping.offset.saturating_add(mapping.len);
            let map_first = mapping.offset / PAGE_SIZE;
            let map_last = map_end.div_ceil(PAGE_SIZE);
            let mut page = map_first.max(first);
            let mut retained = false;
            while page < map_last {
                let Some(offset) = page
                    .checked_mul(PAGE_SIZE)
                    .and_then(|page_start| page_start.checked_sub(mapping.offset))
                else {
                    break;
                };
                let Some(address) = mapping.start.checked_add(offset) else {
                    break;
                };
                let Some(virt) = VirtAddr::new(address) else {
                    let tables = owner
                        .take()
                        .map(table_retire::RemovalOwner::abandon)
                        .unwrap_or_else(table_retire::QuarantinedTables::empty);
                    table_retire::quarantine_unmap(frames, mappings, tables);
                    return Err(Errno::EINVAL);
                };
                let translated = match self.aspace.mapper() {
                    Ok(mut mapper) => match mapper.translate_checked(virt) {
                        Ok(translated) => translated,
                        Err(error) => {
                            let tables = owner
                                .take()
                                .map(table_retire::RemovalOwner::abandon)
                                .unwrap_or_else(table_retire::QuarantinedTables::empty);
                            table_retire::quarantine_unmap(frames, mappings, tables);
                            return Err(map_errno(error));
                        }
                    },
                    Err(error) => {
                        let tables = owner
                            .take()
                            .map(table_retire::RemovalOwner::abandon)
                            .unwrap_or_else(table_retire::QuarantinedTables::empty);
                        table_retire::quarantine_unmap(frames, mappings, tables);
                        return Err(map_errno(error));
                    }
                };
                if let Some((physical, _, _)) = translated {
                    if owner.is_none() {
                        owner = match table_retire::RemovalOwner::begin(
                            &self.aspace,
                            scope_start,
                            scope_len,
                        ) {
                            Some(owner) => Some(owner),
                            None => {
                                table_retire::quarantine_unmap(
                                    frames,
                                    mappings,
                                    table_retire::QuarantinedTables::empty(),
                                );
                                return Err(Errno::ENOMEM);
                            }
                        };
                    }
                    if !retained {
                        mappings.push(mapping.clone());
                        retained = true;
                    }
                    let Some(owner_ref) = owner.as_mut() else {
                        table_retire::quarantine_unmap(
                            frames,
                            mappings,
                            table_retire::QuarantinedTables::empty(),
                        );
                        return Err(Errno::EINVAL);
                    };
                    if let Err(error) = owner_ref.unmap_page(&mut self.aspace, virt) {
                        let tables = owner
                            .take()
                            .map(table_retire::RemovalOwner::abandon)
                            .unwrap_or_else(table_retire::QuarantinedTables::empty);
                        table_retire::quarantine_unmap(frames, mappings, tables);
                        return Err(map_errno(error));
                    }
                    if !mapping.shared && mapping.object.frame_at(page) != Some(physical.0) {
                        frames.push(physical.0);
                    }
                    range_start = range_start.min(address);
                    range_end = range_end.max(address.saturating_add(PAGE_SIZE));
                }
                page = page.saturating_add(1);
            }
            if tail != 0 && first != 0 {
                let page = first.saturating_sub(1);
                if page >= map_first && page < map_last {
                    let Some(offset) = page
                        .checked_mul(PAGE_SIZE)
                        .and_then(|page_start| page_start.checked_sub(mapping.offset))
                    else {
                        continue;
                    };
                    let Some(address) = mapping.start.checked_add(offset) else {
                        continue;
                    };
                    if let Some(virt) = VirtAddr::new(address) {
                        let translated = match self.aspace.mapper() {
                            Ok(mut mapper) => match mapper.translate_checked(virt) {
                                Ok(translated) => translated,
                                Err(error) => {
                                    let tables = owner
                                        .take()
                                        .map(table_retire::RemovalOwner::abandon)
                                        .unwrap_or_else(table_retire::QuarantinedTables::empty);
                                    table_retire::quarantine_unmap(frames, mappings, tables);
                                    return Err(map_errno(error));
                                }
                            },
                            Err(error) => {
                                let tables = owner
                                    .take()
                                    .map(table_retire::RemovalOwner::abandon)
                                    .unwrap_or_else(table_retire::QuarantinedTables::empty);
                                table_retire::quarantine_unmap(frames, mappings, tables);
                                return Err(map_errno(error));
                            }
                        };
                        if let Some((physical, _, _)) = translated
                            && mapping.object.frame_at(page) != Some(physical.0)
                        {
                            private_tails
                                .push((physical.0, usize::try_from(tail).unwrap_or(usize::MAX)));
                        }
                    }
                }
            }
        }
        for (physical, tail) in private_tails {
            let destination = frame::phys_to_virt(frame::PhysAddr(physical));
            if destination.is_null() || tail >= PAGE_SIZE as usize {
                continue;
            }
            // SAFETY: the destination is the live private page; the tail is inside it and the
            // bytes at and beyond the new EOF must read as zero.
            unsafe {
                core::ptr::write_bytes(
                    destination.add(tail),
                    0,
                    (PAGE_SIZE as usize).saturating_sub(tail),
                );
            }
        }
        if range_start == u64::MAX {
            return Ok(None);
        }
        let Some(owner) = owner else {
            let tables = table_retire::QuarantinedTables::empty();
            table_retire::quarantine_unmap(frames, mappings, tables);
            return Err(Errno::ENOMEM);
        };
        let Some(pending_tables) = owner.seal() else {
            table_retire::quarantine_unmap(
                frames,
                mappings,
                table_retire::QuarantinedTables::empty(),
            );
            return Err(Errno::ENOMEM);
        };
        Ok(Some(UnmapDeferred {
            frames: Some(frames),
            mappings: Some(mappings),
            pending_tables: Some(pending_tables),
            // These page records disappear with their frames after all
            // aliases are retired. They cannot be made writable again.
            writes: Some(DeferredWrites::default()),
        }))
    }

    /// Clip the object side table to the range. Returns true when the table intersecting the
    /// range was edited; a table with no intersection is left untouched and not rebuilt.
    fn remove_object_range(&mut self, start: u64, len: u64) -> bool {
        let end = start.saturating_add(len);
        let mut first = None;
        let mut last = 0usize;
        for (index, mapping) in self.objects.iter().enumerate() {
            if mapping.start.saturating_add(mapping.len) > start && mapping.start < end {
                first.get_or_insert(index);
                last = index.saturating_add(1);
            }
        }
        let Some(first) = first else {
            return false;
        };
        let (Some(first_mapping), Some(last_mapping)) = (
            self.objects.get(first),
            self.objects.get(last.saturating_sub(1)),
        ) else {
            return false;
        };
        let left = (first_mapping.start < start).then(|| {
            let mut left = first_mapping.clone();
            left.len = start.saturating_sub(first_mapping.start);
            left
        });
        let right = (last_mapping.start.saturating_add(last_mapping.len) > end).then(|| {
            let mut right = last_mapping.clone();
            right.start = end;
            right.len = last_mapping
                .start
                .saturating_add(last_mapping.len)
                .saturating_sub(end);
            right.offset = last_mapping
                .offset
                .saturating_add(end.saturating_sub(last_mapping.start));
            right
        });
        replace_side_table_range(&mut self.objects, first, last, left, right);
        true
    }

    /// Clip the inheritance side table to the range. Returns true when it was edited.
    fn remove_inherit_range(&mut self, start: u64, len: u64) -> bool {
        let end = start.saturating_add(len);
        let mut first = None;
        let mut last = 0usize;
        for (index, range) in self.inherit.iter().enumerate() {
            if range.start.saturating_add(range.len) > start && range.start < end {
                first.get_or_insert(index);
                last = index.saturating_add(1);
            }
        }
        let Some(first) = first else {
            return false;
        };
        let (Some(first_range), Some(last_range)) = (
            self.inherit.get(first),
            self.inherit.get(last.saturating_sub(1)),
        ) else {
            return false;
        };
        let first_range = *first_range;
        let last_range = *last_range;
        let left = (first_range.start < start).then(|| InheritRange {
            len: start.saturating_sub(first_range.start),
            ..first_range
        });
        let right = (last_range.start.saturating_add(last_range.len) > end).then(|| InheritRange {
            start: end,
            len: last_range
                .start
                .saturating_add(last_range.len)
                .saturating_sub(end),
            ..last_range
        });
        replace_side_table_range(&mut self.inherit, first, last, left, right);
        true
    }

    fn overlaps_mmio(&self, start: u64, len: u64) -> bool {
        let end = start.saturating_add(len);
        self.mmio
            .iter()
            .any(|mapping| start < mapping.start.saturating_add(mapping.len) && mapping.start < end)
    }

    /// Clip the MMIO side table to the range. Returns true when it was edited.
    fn remove_mmio_range(&mut self, start: u64, len: u64) -> bool {
        let end = start.saturating_add(len);
        let mut first = None;
        let mut last = 0usize;
        for (index, mapping) in self.mmio.iter().enumerate() {
            if mapping.start.saturating_add(mapping.len) > start && mapping.start < end {
                first.get_or_insert(index);
                last = index.saturating_add(1);
            }
        }
        let Some(first) = first else {
            return false;
        };
        let (Some(first_mapping), Some(last_mapping)) =
            (self.mmio.get(first), self.mmio.get(last.saturating_sub(1)))
        else {
            return false;
        };
        let first_mapping = *first_mapping;
        let last_mapping = *last_mapping;
        let left = (first_mapping.start < start).then(|| MmioMapping {
            start: first_mapping.start,
            len: start.saturating_sub(first_mapping.start),
        });
        let right =
            (last_mapping.start.saturating_add(last_mapping.len) > end).then(|| MmioMapping {
                start: end,
                len: last_mapping
                    .start
                    .saturating_add(last_mapping.len)
                    .saturating_sub(end),
            });
        replace_side_table_range(&mut self.mmio, first, last, left, right);
        true
    }

    /// Clip the DMA side table to the range. Returns true when it was edited.
    fn remove_dma_range(&mut self, start: u64, len: u64) -> bool {
        let end = start.saturating_add(len);
        let mut first = None;
        let mut last = 0usize;
        for (index, mapping) in self.dma.iter().enumerate() {
            if mapping.start.saturating_add(mapping.len) > start && mapping.start < end {
                first.get_or_insert(index);
                last = index.saturating_add(1);
            }
        }
        let Some(first) = first else {
            return false;
        };
        let (Some(first_mapping), Some(last_mapping)) =
            (self.dma.get(first), self.dma.get(last.saturating_sub(1)))
        else {
            return false;
        };
        let left = (first_mapping.start < start).then(|| DmaMapping {
            len: start.saturating_sub(first_mapping.start),
            offset: first_mapping.offset,
            buffer: first_mapping.buffer.clone(),
            ..*first_mapping
        });
        let right =
            (last_mapping.start.saturating_add(last_mapping.len) > end).then(|| DmaMapping {
                start: end,
                len: last_mapping
                    .start
                    .saturating_add(last_mapping.len)
                    .saturating_sub(end),
                offset: last_mapping
                    .offset
                    .saturating_add(end.saturating_sub(last_mapping.start)),
                buffer: last_mapping.buffer.clone(),
            });
        replace_side_table_range(&mut self.dma, first, last, left, right);
        true
    }
}

/// Release frames proven safe by a fresh-map outcome and retain any unexpected rejections.
fn free_recorded_frames(frames: &[frame::PhysAddr]) -> (u64, bool) {
    let mut freed = 0u64;
    let mut retained = false;
    for chunk in frames.chunks(frame::FREE_BATCH_CAPACITY) {
        let result = frame::free_batch(chunk);
        freed = freed.saturating_add(result.freed as u64);
        if !result.rejected.is_empty() {
            if result.rejected.retained_len() > 0 {
                retained = true;
            }
            table_retire::quarantine_rejected_frames(result.rejected);
        }
    }
    (freed, retained)
}

/// Reconcile one failed fresh-map batch using the mapper's exact per-frame outcomes.
///
/// Returns `(freed, any_retained, unresolved_leaf)` so the caller can fence exactly the virtual
/// slots whose leaves could not be proven removed.
fn reconcile_fresh_outcomes(
    frames: &[frame::PhysAddr],
    outcomes: &[FreshFrameOutcome],
) -> (u64, bool, bool) {
    let mut freed = 0u64;
    let mut any_retained = false;
    let mut unresolved_leaf = false;
    let mut safe = [frame::PhysAddr(0); frame::FREE_BATCH_CAPACITY];
    let mut retained = [frame::PhysAddr(0); frame::FREE_BATCH_CAPACITY];
    let mut safe_len = 0usize;
    let mut retained_len = 0usize;
    for (index, physical) in frames.iter().enumerate() {
        let outcome = outcomes
            .get(index)
            .copied()
            .unwrap_or(FreshFrameOutcome::Unresolved);
        let safe_to_release = matches!(
            outcome,
            FreshFrameOutcome::Cleared
                | FreshFrameOutcome::NeverInstalled
                | FreshFrameOutcome::PreExisting
        );
        if safe_to_release {
            if let Some(slot) = safe.get_mut(safe_len) {
                *slot = *physical;
                safe_len = safe_len.saturating_add(1);
            }
            if safe_len == frame::FREE_BATCH_CAPACITY {
                let (batch_freed, rejected) =
                    free_recorded_frames(safe.get(..safe_len).unwrap_or(&[]));
                freed = freed.saturating_add(batch_freed);
                any_retained |= rejected;
                safe_len = 0;
            }
        } else {
            any_retained = true;
            unresolved_leaf = true;
            if let Some(slot) = retained.get_mut(retained_len) {
                *slot = *physical;
                retained_len = retained_len.saturating_add(1);
            }
            if retained_len == frame::FREE_BATCH_CAPACITY {
                table_retire::quarantine_retained_rollback(
                    retained.get(..retained_len).unwrap_or(&[]),
                );
                retained_len = 0;
            }
        }
    }
    if safe_len > 0 {
        let (batch_freed, rejected) = free_recorded_frames(safe.get(..safe_len).unwrap_or(&[]));
        freed = freed.saturating_add(batch_freed);
        any_retained |= rejected;
    }
    if retained_len > 0 {
        table_retire::quarantine_retained_rollback(retained.get(..retained_len).unwrap_or(&[]));
    }
    (freed, any_retained, unresolved_leaf)
}

/// Replace `first..last` in a side table with up to two fragments without allocating.
///
/// Callers reserve any net growth before the destructive page-table step. Draining and
/// inserting inside that reserved capacity avoids `Vec::splice`'s temporary allocation for a
/// non-exact-length replacement iterator.
fn replace_side_table_range<T>(
    table: &mut Vec<T>,
    first: usize,
    last: usize,
    left: Option<T>,
    right: Option<T>,
) {
    if first >= last {
        return;
    }
    let replaced = last.saturating_sub(first);
    let replacement = usize::from(left.is_some()).saturating_add(usize::from(right.is_some()));
    let new_len = table
        .len()
        .saturating_sub(replaced)
        .saturating_add(replacement);
    debug_assert!(
        new_len <= table.capacity(),
        "side-table replacement capacity must be reserved before mutation"
    );
    table.drain(first..last);
    let mut index = first;
    if let Some(left) = left {
        table.insert(index, left);
        index = index.saturating_add(1);
    }
    if let Some(right) = right {
        table.insert(index, right);
    }
}

/// A complete address-space owner retained after ordinary destruction failed.
struct QuarantinedSpace {
    root: u64,
    incarnation: RootIncarnation,
    retirement: Option<crate::memory::root_lifecycle::Retirement<'static>>,
    retryable: bool,
    owner: UserAddressSpace,
}

static QUARANTINED_SPACES: Mutex<Vec<QuarantinedSpace>> = Mutex::new(Vec::new());

impl UserAddressSpace {
    /// Move every owned field out for containment after a failed reclaim; the caller keeps the
    /// resulting owner alive until cleanup is retried or terminal containment is entered.
    fn take_owner_for_quarantine(&mut self) -> UserAddressSpace {
        // SAFETY: `self` is the consumed Drop value; `aspace` is only moved once and the
        // original field remains `ManuallyDrop`, so no second destructor can run.
        let aspace = unsafe { core::mem::ManuallyDrop::take(&mut self.aspace) };
        let vmas = core::mem::replace(&mut self.vmas, Vmas::new(USER_MIN..USER_END));
        let objects = core::mem::take(&mut self.objects);
        let mmio = core::mem::take(&mut self.mmio);
        let dma = core::mem::take(&mut self.dma);
        let inherit = core::mem::take(&mut self.inherit);
        UserAddressSpace {
            aspace: core::mem::ManuallyDrop::new(aspace),
            space_id: self.space_id,
            vmas,
            objects,
            mmio,
            dma,
            inherit,
            mapping_generation: self.mapping_generation,
            mmap_base: self.mmap_base,
            stack_base: self.stack_base,
        }
    }

    /// Move the complete owner into containment; storage is reserved before any field moves.
    fn park_quarantine(
        &mut self,
        root: u64,
        incarnation: RootIncarnation,
        retirement: Option<crate::memory::root_lifecycle::Retirement<'static>>,
        retryable: bool,
    ) {
        let mut table = QUARANTINED_SPACES.lock();
        if table.try_reserve(1).is_err() {
            drop(table);
            crate::arch::halt();
        }
        let owner = self.take_owner_for_quarantine();
        table.push(QuarantinedSpace {
            root,
            incarnation,
            retirement,
            retryable,
            owner,
        });
    }

    /// Close admission and preserve the complete owner when ordinary destruction cannot pin.
    fn contain_failed_reclaim(&mut self) {
        let root = self.aspace.root().0;
        let incarnation = self.aspace.root_incarnation();
        {
            let _lifecycle = backing_lifecycle();
            self.ensure_containment_protection();
        }
        // Retain the original retirement token (including its original had_borrows departure
        // obligation) for the full containment and retry lifetime.
        let retirement = ROOT_LIFECYCLE.begin_retirement(root, incarnation).ok();
        self.park_quarantine(root, incarnation, retirement, true);
    }
}

fn requarantine_space(
    root: u64,
    incarnation: RootIncarnation,
    retirement: Option<crate::memory::root_lifecycle::Retirement<'static>>,
    owner: UserAddressSpace,
) {
    let mut table = QUARANTINED_SPACES.lock();
    if table.try_reserve(1).is_err() {
        drop(table);
        core::mem::forget(owner);
        crate::arch::halt();
    }
    table.push(QuarantinedSpace {
        root,
        incarnation,
        retirement,
        retryable: true,
        owner,
    });
}

/// Number of complete owners retained by failed ordinary destruction.
#[allow(dead_code)]
pub(crate) fn quarantined_spaces() -> usize {
    QUARANTINED_SPACES.lock().len()
}

/// Retry one contained destruction exactly once after its recoverable condition clears.
#[allow(dead_code)]
pub(crate) fn retry_quarantined_destruction(incarnation: RootIncarnation) -> bool {
    let entry = {
        let mut table = QUARANTINED_SPACES.lock();
        let Some(index) = table
            .iter()
            .position(|entry| entry.incarnation == incarnation)
        else {
            return false;
        };
        if !table.get(index).is_some_and(|entry| entry.retryable) {
            return false;
        }
        table.remove(index)
    };
    retry_transfer_pause_point();
    let QuarantinedSpace {
        root,
        incarnation: entry_incarnation,
        mut retirement,
        owner,
        ..
    } = entry;
    let mut owner = core::mem::ManuallyDrop::new(owner);
    if owner.reclaim_with_retirement(false, &mut retirement) {
        owner.drop_empty_storage();
        true
    } else {
        // SAFETY: reclaim failed before consuming the inner root owner; restore the complete
        // owner and original retirement token without running its destructor twice.
        let owner = unsafe { core::mem::ManuallyDrop::take(&mut owner) };
        requarantine_space(root, entry_incarnation, retirement, owner);
        false
    }
}

impl Drop for UserAddressSpace {
    fn drop(&mut self) {
        if self.reclaim(false) {
            return;
        }
        self.contain_failed_reclaim();
    }
}

impl ObjectMapping {
    /// The identity of the shared mapping that can reinstall the same physical frame.
    pub(crate) fn shared_id_at(mappings: &[Self], address: u64) -> u64 {
        let index = mappings.partition_point(|m| m.start.saturating_add(m.len) <= address);
        mappings
            .get(index)
            .filter(|m| m.shared && m.contains(address))
            .map_or(0, |m| m.id)
    }

    fn contains(&self, address: u64) -> bool {
        address >= self.start && address < self.start.saturating_add(self.len)
    }
}

impl Clone for ObjectMapping {
    fn clone(&self) -> Self {
        self.object.add_client_ref();
        Self {
            id: self.id,
            start: self.start,
            len: self.len,
            offset: self.offset,
            object: Arc::clone(&self.object),
            grant: self.grant.clone(),
            text_hold: self.text_hold.clone(),
            shared: self.shared,
            next_file_fault: self.next_file_fault,
        }
    }
}

impl Drop for ObjectMapping {
    fn drop(&mut self) {
        self.object.remove_client_ref();
    }
}

/// Revoke every live alias of `object` at or beyond `new_size` across all processes.
///
/// The provider calls this from `FILE_BACKING_CTL FINISH` after committing a shrink. One
/// address space is edited at a time; the lock is dropped before the root-scoped shootdown.
pub fn revoke_backing_pages(object: &Arc<MemObject>, new_size: u64) -> Result<(), Errno> {
    let _lifecycle = BACKING_LIFECYCLE.write();
    if table_retire::has_quarantined_mapping(object)
        || object.has_borrowed_mapping()
        || is_contained_backing_id(object.id())
    {
        return Err(Errno::EIO);
    }
    revoke_pause_point();
    // Close fault admission first. The object still owns all physical pages
    // until the final acknowledgement, even if an address space disappears.
    let old_size = object.content_size();
    object.set_content_size(new_size);
    let mut result = Ok(());
    for process in crate::process::processes() {
        let listed_alias = has_mem_alias(process.id, object.id());
        let work = {
            let mut guard = process.address_space.lock();
            let Some(space) = guard.as_mut() else {
                continue;
            };
            if !listed_alias && !space.has_object_mapping(object.id()) {
                continue;
            }
            match space.revoke_object_beyond(object.id(), new_size) {
                Ok(work) => work,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        };
        if let Some(work) = work
            && !work.finish()
        {
            result = Err(Errno::EIO);
            break;
        }
    }
    if result.is_err() {
        // Uncertainty or an unconfirmed removal forbids truncation. Restore fault admission to
        // the old size; all object-owned frames remain retained.
        object.set_content_size(old_size);
        return result;
    }
    // No acknowledgement from the removed leaves can apply to a page
    // instantiated later at the same offset. This also consumes entries
    // left by an earlier write-protect whose flush had not completed.
    let first = new_size.div_ceil(PAGE_SIZE);
    PAGER_REVOCATIONS.lock().retain_mut(|pending| {
        pending
            .entries
            .retain(|entry| !Arc::ptr_eq(&entry.object, object) || entry.page < first);
        !pending.entries.is_empty()
    });
    object.truncate_from(new_size)
}

/// True when this address space owns a private frame at `address`.
///
/// Initfs image pages and shared or not-yet-copied object pages belong to another owner. A
/// private copy of either is process-owned even when a fork made it shared.
fn private_frame(vma: Vma, objects: &[ObjectMapping], address: u64, physical: u64) -> bool {
    match vma.backing() {
        Backing::Initfs { .. } => !initfs_contains(physical),
        Backing::Anonymous => {
            if let Some(mapping) = objects.iter().find(|mapping| mapping.contains(address)) {
                !mapping.shared
                    && mapping.object.frame_at(
                        mapping
                            .offset
                            .saturating_add(address.saturating_sub(mapping.start))
                            / PAGE_SIZE,
                    ) != Some(physical)
            } else {
                true
            }
        }
    }
}

/// True when this address space is the sole owner of a private frame.
///
/// A frame shared with a forked child is released through [`frame::release_shared`] instead of
/// being freed, so teardown cannot free a frame the child still maps.
fn page_owned(vma: Vma, objects: &[ObjectMapping], address: u64, physical: u64) -> bool {
    private_frame(vma, objects, address, physical) && !frame::is_shared(frame::PhysAddr(physical))
}

fn in_device_ranges(start: u64, len: u64, mmio: &[MmioMapping], dma: &[(u64, u64)]) -> bool {
    let end = start.saturating_add(len);
    mmio.iter()
        .any(|mapping| start < mapping.start.saturating_add(mapping.len) && mapping.start < end)
        || dma.iter().any(|(map_start, map_len)| {
            start < map_start.saturating_add(*map_len) && *map_start < end
        })
}

/// True when `address` lies in an MMIO or DMA window, whose frames are not process-owned.
fn address_in_device_range(address: u64, mmio: &[MmioMapping], dma: &[DmaMapping]) -> bool {
    mmio.iter().any(|mapping| mapping.contains(address))
        || dma.iter().any(|mapping| mapping.contains(address))
}

fn pages_in(len: u64) -> Result<u64, Errno> {
    if len == 0 || !len.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    Ok(len / PAGE_SIZE)
}

/// True when the S906 unmap metadata diagnostics are enabled (`s906-unmapcheck`).
fn trace_s906() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s906-unmapcheck")
}

/// True when the S931 affected-entry VMA diagnostics are enabled (`s931-vmacheck`).
///
/// The token is read once: the boot command line is immutable and protect/unmap are hot paths.
fn trace_s931() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s931-vmacheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// True when the S915 anonymous-map batching diagnostics are enabled (`s915-anoncheck`).
///
/// The token is read once: the boot command line is immutable and the mapping path is hot.
fn trace_s915() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s915-anoncheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// True when the S930 pager writeback batching counters are enabled (`s930-pagercheck`).
pub(crate) fn trace_s930() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s930-pagercheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Counters of one S915 anonymous-map transaction, printed only under `s915-anoncheck`.
struct S915Trace {
    len: u64,
    pages: u64,
    alloc_batches: u64,
    leaf_batches: u64,
    frames: u64,
    allocated: u64,
    freed: u64,
    present: u64,
    free_before: u64,
}

/// Report one successful anonymous mapping: frames, zeroed bytes and batch counts.
fn trace_s915_mapped(trace: S915Trace) {
    crate::kprintln!(
        "s915: anon len={} pages={} alloc-batches={} leaf-batches={} frames={} zeroed-bytes={} free-before={} free-after={}",
        trace.len,
        trace.pages,
        trace.alloc_batches,
        trace.leaf_batches,
        trace.frames,
        trace.allocated.saturating_mul(PAGE_SIZE),
        trace.free_before,
        frame::stats().free_bytes
    );
}

/// Report one failed anonymous mapping after its rollback: no leaf and no frame may remain.
fn trace_s915_failed(trace: S915Trace) {
    crate::kprintln!(
        "s915: anon-fail len={} pages={} alloc-batches={} leaf-batches={} frames={} allocated={} freed={} leaked={} present={} free-before={} free-after={}",
        trace.len,
        trace.pages,
        trace.alloc_batches,
        trace.leaf_batches,
        trace.frames,
        trace.allocated,
        trace.freed,
        trace.allocated.saturating_sub(trace.freed),
        trace.present,
        trace.free_before,
        frame::stats().free_bytes
    );
}

/// Bounded boot diagnostics for comparing concurrent file mappings. The
/// opaque slot identifies the physical frame only while both views are live;
/// a recycled frame may occupy the same slot in a later generation.
pub(crate) fn trace_file_leaves() -> bool {
    file_leaf_trace_mode() != FileLeafTrace::Off
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum FileLeafTrace {
    Off = 1,
    All = 2,
    Executable = 3,
}

fn file_leaf_trace_mode() -> FileLeafTrace {
    static MODE: AtomicU8 = AtomicU8::new(0);
    match MODE.load(Ordering::Relaxed) {
        1 => FileLeafTrace::Off,
        2 => FileLeafTrace::All,
        3 => FileLeafTrace::Executable,
        _ => {
            let mut cmdline = crate::memory::paging::cmdline().split_ascii_whitespace();
            let mode = if cmdline.clone().any(|token| token == "trace-file-leaves") {
                FileLeafTrace::All
            } else if cmdline.any(|token| token == "trace-file-rx") {
                FileLeafTrace::Executable
            } else {
                FileLeafTrace::Off
            };
            MODE.store(mode as u8, Ordering::Relaxed);
            mode
        }
    }
}

fn trace_file_leaf(space: u32, object: u64, page: u64, frame: u64, protection: u8, address: u64) {
    static SAMPLES: AtomicU32 = AtomicU32::new(0);
    let mode = file_leaf_trace_mode();
    let executable = protection & prot::EXEC as u8 != 0;
    if mode == FileLeafTrace::Off
        || (mode == FileLeafTrace::Executable && !executable)
        || SAMPLES.load(Ordering::Relaxed) > 64
    {
        return;
    }
    let n = SAMPLES.fetch_add(1, Ordering::Relaxed);
    if n >= 64 {
        if n == 64 {
            crate::kprintln!("file-leaf: samples truncated");
        }
        return;
    }
    if let Some(slot) = file_frame_slot(frame) {
        crate::kprintln!(
            "file-leaf: space={space} object={object} page={page} frame={slot} prot={protection}"
        );
        if executable {
            crate::kprintln!("file-rx: va={address:#x} s={space} o={object} p={page} f={slot}");
        }
    }
}

fn file_frame_slot(frame: u64) -> Option<usize> {
    static FRAMES: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
    let key = frame | 1;
    for (slot, value) in FRAMES.iter().enumerate() {
        if value
            .compare_exchange(0, key, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
            || value.load(Ordering::Relaxed) == key
        {
            return Some(slot);
        }
    }
    None
}

#[inline]
fn publish_executable(physical: PhysAddr, protection: u8) {
    #[cfg(target_arch = "aarch64")]
    if protection & prot::EXEC as u8 != 0 {
        // SAFETY: called under the address-space lock for a live RAM leaf
        // or an object frame retained by the mapping. MMIO is excluded.
        unsafe {
            crate::arch::mmu::publish_code(
                frame::phys_to_virt(frame::PhysAddr(physical.0)) as u64,
                PAGE_SIZE,
            );
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    let _ = (physical, protection);
}

fn leaf_flags(prot: u8, writable: bool) -> PageFlags {
    if prot == 0 {
        none_leaf_flags()
    } else if prot & (prot::EXEC as u8) != 0 {
        PageFlags::user_rx()
    } else if writable && prot & (prot::WRITE as u8) != 0 {
        PageFlags::user_rw()
    } else {
        PageFlags::user_ro()
    }
}

/// A present but supervisor-only leaf, the x86-64 encoding of `PROT_NONE`.
///
/// The hardware has no separate "no read" bit, so clearing the user bit is what makes every
/// ring-3 access fault. The frame stays present so `UNMAP` and `PROTECT` can find and re-use it.
fn none_leaf_flags() -> PageFlags {
    PageFlags::from_bits(PRESENT | NO_EXECUTE)
}

/// True when every present leaf in `[address, address + length)` is user-accessible.
///
/// x86-64 `rep movsb` at CPL0 ignores the U/S bit on reads, so `PROT_NONE`'s present
/// supervisor-only leaf is readable by `copy_from_user` unless the kernel checks it in software.
/// A not-present page is allowed through: the copy's fault fixup/VM fault path is responsible for
/// resolving it or returning EFAULT. A present supervisor leaf is rejected with EFAULT here.
///
/// The walk is one page-table traversal per 4 KiB page in the range; `copy_to_user` does not need
/// it because a user write to the supervisor leaf faults in hardware. The software reader guard
/// spans the complete traversal, so a concurrent unmap may detach the child tables and complete
/// its TLB shootdown while this reader is paused, but the allocator release remains blocked until
/// this guard is dropped.
#[cfg(target_arch = "x86_64")]
pub fn user_range_user_accessible(root: u64, address: u64, length: u64) -> bool {
    let _reader = crate::memory::table_reader::TableReaderGuard::enter();
    paging::user_range_user_accessible_walk(root, address, length)
}

/// Map one 4 KiB user leaf. Ancestor tables are user-traversable even when the leaf itself is
/// supervisor-only, allowing a later `PROTECT` to make the reservation accessible. In particular,
/// never publish a readable seed and narrow it afterwards: a peer CPU could cache that seed.
fn map_user_page(
    mapper: &mut AddressSpaceMapper<'_>,
    virt: VirtAddr,
    physical: PhysAddr,
    prot: u8,
    flags: PageFlags,
) -> Result<(), MapError> {
    if prot == 0 {
        mapper.map_with_user_tables(virt, physical, none_leaf_flags(), PageSize::Size4K)
    } else {
        mapper.map(virt, physical, flags, PageSize::Size4K)
    }
}

fn initfs_physical_range() -> Option<(u64, u64)> {
    // SAFETY: paging published the copied BootInfo before user processes exist and it is
    // immutable afterwards.
    let info = unsafe { &*paging::boot_info_ptr() };
    if info.initfs.base == 0 || info.initfs.len == 0 {
        None
    } else {
        Some((info.initfs.base, info.initfs.len))
    }
}

fn initfs_contains(physical: u64) -> bool {
    initfs_physical_range()
        .is_some_and(|(base, len)| physical >= base && physical < base.saturating_add(len))
}

fn is_capture_address(address: u64) -> bool {
    address >= capture_window::BASE
        && address < capture_window::BASE.saturating_add(capture_window::SIZE)
}

fn overlaps_capture_window(start: u64, len: u64) -> bool {
    let end = start.saturating_add(len);
    start < capture_window::BASE.saturating_add(capture_window::SIZE) && capture_window::BASE < end
}

fn vma_errno(error: VmaError) -> Errno {
    match error {
        VmaError::Overlap => Errno::EEXIST,
        VmaError::Unmapped => Errno::EINVAL,
        VmaError::AuthorityExceeded => Errno::EACCES,
        VmaError::OutOfMemory => Errno::ENOMEM,
        _ => Errno::EINVAL,
    }
}

fn map_errno(error: MapError) -> Errno {
    match error {
        MapError::OutOfFrames => Errno::ENOMEM,
        MapError::WriteExecute => Errno::EINVAL,
        MapError::AlreadyMapped => Errno::EEXIST,
        MapError::UnreadableTable | MapError::RollbackIncomplete => Errno::EIO,
        _ => Errno::EINVAL,
    }
}

static FORCE_RESTORE_FAILURE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Selftest hook: fail the next temporary-root restoration once.
#[allow(dead_code)]
pub(crate) fn arm_restore_failure() {
    FORCE_RESTORE_FAILURE.store(true, Ordering::SeqCst);
}

/// Run `function` with a borrowed target user root temporarily installed on this CPU.
///
/// The target borrow was acquired under the address-space lifetime interlock. This helper holds
/// the scheduler critical section, borrows the saved root, switches through the lifecycle
/// activation/publication path with the matching borrow witness, runs the boundary hooks,
/// restores the saved root and releases both borrows. Refusal leaves the saved root installed;
/// a failed restoration recovers the kernel root before releasing protection, or halts while
/// both borrows remain live if recovery itself fails.
pub(crate) fn with_borrowed_user_root<R>(
    target: RootBorrow<'static>,
    function: impl FnOnce() -> R,
) -> Option<R> {
    let _guard = crate::sync::critical();
    let cpu = crate::sched::smp::percpu::this_cpu();
    let outcome = temporary_root::run_temporary_root(
        &ROOT_LIFECYCLE,
        cpu,
        target,
        0,
        |root, incarnation, asid, borrow| {
            // SAFETY: the target root is borrowed and active, and the kernel stack/code are
            // mapped in the shared kernel half of both roots.
            unsafe { activate_borrowed_user_root(root, incarnation, asid, borrow) }
        },
        |root, incarnation, asid, borrow| {
            if FORCE_RESTORE_FAILURE.swap(false, Ordering::SeqCst) {
                return false;
            }
            // SAFETY: the saved root is borrowed and active, and the kernel stack/code are
            // mapped in the shared kernel half of both roots.
            unsafe { activate_borrowed_user_root(root, incarnation, asid, borrow) }
        },
        try_activate_kernel_space,
        temporary_root::temporary_root_pause,
        || crate::arch::halt(),
        function,
    );
    match outcome {
        TemporaryRootOutcome::Completed { result, .. } => Some(result),
        TemporaryRootOutcome::Refused | TemporaryRootOutcome::RestoreFailed => None,
    }
}

/// Activate a user page-table root on the current CPU.
///
/// # Safety
///
/// `root` must be the live root of an `AddressSpace` owned by the caller, and this code and its
/// kernel stack must be mapped in the shared kernel half of both the old and the new root. The
/// caller must not touch the old user mappings after the switch.
pub unsafe fn activate_user_root(root: u64, incarnation: RootIncarnation, asid: u16) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let _ = asid;
        install_x86_root(root, incarnation)
    }
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch::mmu::switch_ttbr0(root, incarnation, asid)
    }
}

/// Activate a borrowed user root with its matching lifetime witness.
///
/// Destruction intent may already have marked the root retiring; the witness admits the
/// already-admitted borrower's installation or restoration without permitting fresh users.
pub(crate) unsafe fn activate_borrowed_user_root(
    root: u64,
    incarnation: RootIncarnation,
    asid: u16,
    borrow: &RootBorrow<'_>,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let _ = asid;
        install_x86_root_with_borrow(root, incarnation, Some(borrow))
    }
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch::mmu::switch_ttbr0_borrowed(root, incarnation, asid, borrow)
    }
}

/// Install an x86-64 root through the full lifecycle publication boundary.
///
/// The activation transition is published before the CR3 write and completed only after the
/// hardware installation, matching the scheduler switch and AArch64 TTBR0 paths.
#[cfg(target_arch = "x86_64")]
fn install_x86_root(root: u64, incarnation: RootIncarnation) -> bool {
    install_x86_root_with_borrow(root, incarnation, None)
}

#[cfg(target_arch = "x86_64")]
fn install_x86_root_with_borrow(
    root: u64,
    incarnation: RootIncarnation,
    borrow: Option<&RootBorrow<'_>>,
) -> bool {
    let cpu = crate::sched::smp::percpu::this_cpu();
    let admitted = match borrow {
        Some(borrow) => ROOT_LIFECYCLE.begin_borrowed_activation(cpu, root, incarnation, borrow),
        None => ROOT_LIFECYCLE.begin_activation(cpu, root, incarnation),
    };
    let Ok(activation) = admitted else {
        return false;
    };
    if activation.is_transition() {
        crate::memory::root_lifecycle::switch_pause(
            crate::memory::root_lifecycle::SwitchStage::TransitionPublished,
            cpu,
        );
        crate::memory::root_lifecycle::switch_pause(
            crate::memory::root_lifecycle::SwitchStage::BeforeFinalSync,
            cpu,
        );
        // SAFETY: the lifecycle admitted a live aligned root; reloading CR3 also flushes
        // non-global TLB entries for the old user mappings.
        unsafe {
            core::arch::asm!(
                "mov cr3, {}",
                in(reg) root,
                options(nostack, preserves_flags),
            );
        }
        crate::memory::root_lifecycle::switch_pause(
            crate::memory::root_lifecycle::SwitchStage::AfterFinalSync,
            cpu,
        );
    }
    // Publish the incoming root only after the CR3 write installed it.
    ROOT_LIFECYCLE.complete_activation(activation);
    true
}

/// Try to install the known-safe kernel address-space root (x86-64 kernel CR3).
#[cfg(target_arch = "x86_64")]
fn try_activate_kernel_space() -> bool {
    let Some(root) = paging::kernel_root() else {
        return false;
    };
    let Some(incarnation) = paging::kernel_root_incarnation() else {
        return false;
    };
    install_x86_root(root.0, incarnation)
}

/// Try to install the known-safe kernel address-space root (aarch64 empty TTBR0 root).
#[cfg(target_arch = "aarch64")]
fn try_activate_kernel_space() -> bool {
    let Some(root) = paging::empty_user_root() else {
        return false;
    };
    let Some(incarnation) = paging::empty_user_root_incarnation() else {
        return false;
    };
    crate::arch::mmu::switch_ttbr0(root.0, incarnation, 0)
}
