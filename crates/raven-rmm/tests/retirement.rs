// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! KM-01 host model: detached page-table ownership and completion gating on both encodings.
//!
//! The model drives the real mapper with deterministic physical-memory and completion fakes. It
//! covers single and multi-level pruning, range removal, partial range failure, replacement,
//! allocation-failure cleanup, capacity exhaustion, repeated map/unmap conservation and the
//! rule that no detached table frame becomes reusable before completion is confirmed.

use std::cell::UnsafeCell;
use std::collections::BTreeSet;

use raven_rmm::{
    Aarch64Encoding, DETACHED_TABLES_CAPACITY, DetachedTables, Encoding, FrameAllocator, MapError,
    Mapper, PageFlags, PageSize, PageTable, PhysAddr, PhysMemory, TlbFlusher, VirtAddr,
    X86_64Encoding,
};

const FRAME: u64 = 4096;
const ARENA_FRAMES: u64 = 4096;
const ROOT_FRAME: u64 = 1;

struct FakePhys {
    memory: UnsafeCell<Box<[u8]>>,
}

impl FakePhys {
    fn new() -> Self {
        Self {
            memory: UnsafeCell::new(vec![0u8; (ARENA_FRAMES * FRAME) as usize].into_boxed_slice()),
        }
    }
}

impl PhysMemory for FakePhys {
    fn phys_to_virt(&self, phys: PhysAddr) -> *mut u8 {
        assert!(phys.0.is_multiple_of(FRAME));
        assert!(phys.0 / FRAME < ARENA_FRAMES);
        // SAFETY: the arena is a stable boxed slice and UnsafeCell permits writes through a
        // shared reference; the physical address was bounds checked above.
        unsafe { (*self.memory.get()).as_mut_ptr().add(phys.0 as usize) }
    }
}

struct FakeAlloc {
    next: u64,
    limit: u64,
    free: Vec<u64>,
    allocated: BTreeSet<u64>,
    reject_link_at: Option<usize>,
    linked_calls: usize,
    unlinked_calls: usize,
    free_unlinked_calls: usize,
}

impl FakeAlloc {
    fn new(limit: u64) -> Self {
        Self {
            next: ROOT_FRAME,
            limit,
            free: Vec::new(),
            allocated: BTreeSet::new(),
            reject_link_at: None,
            linked_calls: 0,
            unlinked_calls: 0,
            free_unlinked_calls: 0,
        }
    }

    fn live(&self) -> usize {
        self.allocated.len()
    }

    fn freed(&self) -> usize {
        self.free.len()
    }

    fn is_allocated(&self, frame: PhysAddr) -> bool {
        self.allocated.contains(&(frame.0 / FRAME))
    }
}

impl FrameAllocator for FakeAlloc {
    type Token = ();

    fn allocate(&mut self) -> Option<PhysAddr> {
        let frame = match self.free.pop() {
            Some(frame) => frame,
            None if self.next < self.limit => {
                let frame = self.next;
                self.next += 1;
                frame
            }
            None => return None,
        };
        assert!(
            self.allocated.insert(frame),
            "frame {frame} allocated twice"
        );
        Some(PhysAddr(frame * FRAME))
    }

    fn free(&mut self, frame: PhysAddr) {
        assert!(frame.0.is_multiple_of(FRAME));
        let number = frame.0 / FRAME;
        assert!(
            self.allocated.remove(&number),
            "freeing unallocated frame {number}"
        );
        self.free.push(number);
    }

    fn free_unlinked(&mut self, frame: PhysAddr, _token: ()) {
        self.free_unlinked_calls = self.free_unlinked_calls.saturating_add(1);
        self.free(frame);
    }

    fn table_linked(&mut self, frame: PhysAddr, token: ()) -> Result<(), (PhysAddr, ())> {
        let call = self.linked_calls;
        self.linked_calls = self.linked_calls.saturating_add(1);
        if self.reject_link_at == Some(call) {
            Err((frame, token))
        } else {
            Ok(token)
        }
    }

    fn table_unlinked(&mut self, _frame: PhysAddr, token: ()) -> Result<(), (PhysAddr, ())> {
        self.unlinked_calls = self.unlinked_calls.saturating_add(1);
        Ok(token)
    }
}

#[derive(Default)]
struct FakeTlb {
    pages: Vec<u64>,
    ranges: Vec<(u64, u64)>,
}

impl TlbFlusher for FakeTlb {
    fn flush(&mut self, virt: VirtAddr) {
        self.pages.push(virt.data());
    }

    fn flush_range(&mut self, start: VirtAddr, len: u64) {
        self.ranges.push((start.data(), len));
    }

    fn flush_all(&mut self) {}
}

struct Harness {
    phys: FakePhys,
    alloc: FakeAlloc,
    tlb: FakeTlb,
    root: PhysAddr,
}

impl Harness {
    fn new(limit: u64) -> Self {
        let phys = FakePhys::new();
        let mut alloc = FakeAlloc::new(limit);
        let root = alloc.allocate().expect("root frame");
        Self {
            phys,
            alloc,
            tlb: FakeTlb::default(),
            root,
        }
    }

    fn with<E: Encoding, R>(
        &mut self,
        f: impl FnOnce(&mut Mapper<'_, FakeAlloc, FakePhys, FakeTlb, E>) -> R,
    ) -> R {
        let mut mapper = Mapper::with_encoding_and_identity(
            self.root,
            1,
            &mut self.alloc,
            &self.phys,
            &mut self.tlb,
        )
        .expect("valid root");
        f(&mut mapper)
    }
}

fn virt(address: u64) -> VirtAddr {
    VirtAddr::new_raw(address).expect("non-sentinel address")
}

fn phys(frame: u64) -> PhysAddr {
    PhysAddr(frame * FRAME)
}

fn release_after_completion<A: FrameAllocator, M: PhysMemory, T: TlbFlusher, E: Encoding>(
    mapper: &mut Mapper<'_, A, M, T, E>,
    mut detached: DetachedTables,
) -> usize {
    let count = detached.len();
    assert!(
        detached.seal(),
        "test completion seals the bound collection"
    );
    detached
        .consume(|frames| {
            for frame in frames {
                mapper.allocator_mut().free(*frame);
            }
        })
        .expect("sealed collection");
    count
}

fn begin_removal(harness: &Harness, start: u64, len: u64) -> DetachedTables {
    DetachedTables::begin_removal(harness.root, 1, start, len).expect("bound removal")
}

fn leaf_table_phys<M: PhysMemory, E: Encoding>(
    root: PhysAddr,
    memory: &M,
    address: u64,
    level: u8,
) -> Option<PhysAddr> {
    let virt = virt(address);
    let mut table = PageTable::new(root, (E::PAGE_LEVELS - 1) as u8);
    while table.level() > level {
        let index = table.index_of(virt);
        let entry = table.entry(memory, index)?;
        if !E::is_table(entry.raw(), table.level()) {
            return None;
        }
        table = PageTable::new(entry.address(), table.level().saturating_sub(1));
    }
    Some(table.phys())
}

fn map_one<E: Encoding + 'static>(
    harness: &mut Harness,
    address: u64,
    frame: u64,
    flags: PageFlags,
    size: PageSize,
) {
    harness.with::<E, _>(|mapper| {
        mapper
            .map(virt(address), phys(frame), flags, size)
            .expect("map");
    });
}

fn unmap_detached<E: Encoding>(
    harness: &mut Harness,
    address: u64,
    detached: &mut DetachedTables,
) -> PhysAddr {
    harness.with::<E, _>(|mapper| {
        mapper
            .unmap_retiring(virt(address), detached)
            .expect("unmap")
    })
}

fn run_single_unmap_without_pruning<E: Encoding + 'static>() {
    let mut harness = Harness::new(64);
    let base = 0x0000_0040_0000_0000;
    map_one::<E>(
        &mut harness,
        base,
        20,
        PageFlags::user_rw(),
        PageSize::Size4K,
    );
    map_one::<E>(
        &mut harness,
        base + FRAME,
        21,
        PageFlags::user_rw(),
        PageSize::Size4K,
    );
    let table = leaf_table_phys::<_, E>(harness.root, &harness.phys, base, 0).expect("leaf table");
    let mut detached = begin_removal(&harness, base, FRAME);
    let unmapped = unmap_detached::<E>(&mut harness, base, &mut detached);
    assert_eq!(unmapped, phys(20));
    assert!(detached.is_empty(), "sibling leaf keeps the table attached");
    assert!(harness.alloc.is_allocated(table));
    assert!(
        harness
            .with::<E, _>(|m| m.translate(virt(base + FRAME)))
            .is_some()
    );
    assert!(harness.with::<E, _>(|m| m.translate(virt(base))).is_none());
}

fn run_single_unmap_with_pruning<E: Encoding + 'static>() {
    let mut harness = Harness::new(64);
    let base = 0x0000_0040_0000_0000;
    map_one::<E>(
        &mut harness,
        base,
        20,
        PageFlags::user_rw(),
        PageSize::Size4K,
    );
    let tables = harness.alloc.live() - 1; // root is also allocated
    let mut detached = begin_removal(&harness, base, FRAME);
    unmap_detached::<E>(&mut harness, base, &mut detached);
    assert_eq!(detached.len(), 3, "PML4 -> PDPT -> PD -> PT path");
    assert_eq!(detached.len(), tables);
    // Before completion every detached table remains allocated and unavailable.
    assert_eq!(harness.alloc.freed(), 0);
    let released = harness.with::<E, _>(|mapper| release_after_completion(mapper, detached));
    assert_eq!(released, 3);
    assert_eq!(harness.alloc.freed(), 3);
    assert_eq!(harness.alloc.live(), 1, "only the root remains allocated");
}

fn run_multi_level_pruning<E: Encoding + 'static>() {
    let mut harness = Harness::new(64);
    let base = 0x0000_0040_0000_0000;
    map_one::<E>(
        &mut harness,
        base,
        20,
        PageFlags::user_rw(),
        PageSize::Size4K,
    );
    let before = harness.alloc.live();
    // One 4 KiB leaf in a new top-level region created three intermediate tables plus the
    // mapping; unmapping must detach all three in bottom-up order and keep them allocated.
    let mut detached = begin_removal(&harness, base, FRAME);
    unmap_detached::<E>(&mut harness, base, &mut detached);
    assert_eq!(detached.len(), 3);
    assert_eq!(harness.alloc.live(), before);
    assert_eq!(harness.alloc.freed(), 0);
    let released = harness.with::<E, _>(|mapper| release_after_completion(mapper, detached));
    assert_eq!(released, 3);
    assert_eq!(harness.alloc.freed(), 3);
    assert_eq!(harness.alloc.live(), 1);
}

fn run_range_unmap<E: Encoding + 'static>() {
    let mut harness = Harness::new(2048);
    let base = 0x0000_0040_0000_0000;
    let pages = (512 + 1) as usize;
    let frames: Vec<u64> = (0..pages).map(|i| 100 + i as u64).collect();
    let rmm_frames: Vec<PhysAddr> = frames.iter().map(|frame| phys(*frame)).collect();
    harness.with::<E, _>(|mapper| {
        mapper
            .map_fresh_pages(virt(base), &rmm_frames, PageFlags::user_rw())
            .expect("fresh pages");
    });
    let mut detached = begin_removal(&harness, base, (pages as u64) * FRAME);
    let result = harness.with::<E, _>(|mapper| {
        mapper.unmap_range_retiring(virt(base), (pages as u64) * FRAME, &mut detached)
    });
    let range = result.expect("range unmap");
    assert_eq!(range.leaves, pages as u64);
    assert_eq!(detached.len(), 4, "two PTs, one PD and one PDPT");
    assert_eq!(
        harness.alloc.freed(),
        0,
        "mapper never frees data or table frames"
    );
    let released = harness.with::<E, _>(|mapper| release_after_completion(mapper, detached));
    assert_eq!(released, 4);
    assert_eq!(harness.alloc.live(), 1, "only the root remains allocated");
}

fn run_partial_range_failure<E: Encoding + 'static>() {
    let mut harness = Harness::new(128);
    let base = 0x0000_0040_0000_0000;
    map_one::<E>(
        &mut harness,
        base,
        20,
        PageFlags::user_rw(),
        PageSize::Size4K,
    );
    // base + PAGE is a hole: the first leaf and its three tables are removed/detached, then the
    // range reports NotMapped and publishes the removed prefix.
    let mut detached = begin_removal(&harness, base, 2 * FRAME);
    let result = harness
        .with::<E, _>(|mapper| mapper.unmap_range_retiring(virt(base), 2 * FRAME, &mut detached));
    assert_eq!(result, Err(MapError::NotMapped));
    assert_eq!(detached.len(), 3);
    assert_eq!(detached.removed_range(), Some((base, FRAME)));
    assert_eq!(detached.completion_range(), Some((base, FRAME)));
    assert!(harness.tlb.ranges.contains(&(base, FRAME)));
    assert!(harness.with::<E, _>(|m| m.translate(virt(base))).is_none());
    assert!(
        harness
            .with::<E, _>(|m| m.translate(virt(base + FRAME)))
            .is_none()
    );
    assert_eq!(harness.alloc.freed(), 0);
    // A partial range failure is terminal: the collection cannot be sealed or consumed.
    assert!(!detached.seal());
    assert!(detached.consume(|_| ()).is_none());
    assert_eq!(harness.alloc.freed(), 0);
}

fn run_mapping_replacement_keeps_tables<E: Encoding + 'static>() {
    let mut harness = Harness::new(64);
    let base = 0x0000_0040_0000_0000;
    map_one::<E>(
        &mut harness,
        base,
        20,
        PageFlags::user_rw(),
        PageSize::Size4K,
    );
    let table = leaf_table_phys::<_, E>(harness.root, &harness.phys, base, 0).expect("leaf table");
    let freed = harness.alloc.freed();
    harness.with::<E, _>(|mapper| {
        assert_eq!(mapper.unmap(virt(base)), Ok(phys(20)));
        mapper
            .map(virt(base), phys(21), PageFlags::user_rw(), PageSize::Size4K)
            .expect("replace");
    });
    assert_eq!(
        leaf_table_phys::<_, E>(harness.root, &harness.phys, base, 0),
        Some(table),
        "replacement reuses the attached table and never releases it"
    );
    assert_eq!(harness.alloc.freed(), freed);
}

fn run_allocation_failure_cleanup<E: Encoding + 'static>() {
    let mut harness = Harness::new(64);
    let live = 0x0000_0040_0000_0000;
    map_one::<E>(
        &mut harness,
        live,
        20,
        PageFlags::user_rw(),
        PageSize::Size4K,
    );
    let baseline = harness.alloc.live();
    let freed = harness.alloc.freed();
    // Limit the allocator so a fresh top-level mapping fails after allocating two tables.
    harness.alloc.limit = harness.alloc.next.saturating_add(2);
    let result = harness.with::<E, _>(|mapper| {
        mapper.map(
            virt(0x0000_0080_0000_0000),
            phys(30),
            PageFlags::user_rw(),
            PageSize::Size4K,
        )
    });
    assert_eq!(result, Err(MapError::OutOfFrames));
    assert_eq!(
        harness.alloc.live(),
        baseline,
        "never-linked allocations freed"
    );
    assert_eq!(harness.alloc.freed(), freed + 2);
    assert_eq!(
        harness.with::<E, _>(|m| m.translate(virt(0x0000_0080_0000_0000))),
        None
    );
    assert!(harness.with::<E, _>(|m| m.translate(virt(live))).is_some());
    assert!(leaf_table_phys::<_, E>(harness.root, &harness.phys, live, 0).is_some());
}

fn run_capacity_exhaustion<E: Encoding + 'static>() {
    let mut harness = Harness::new(256);
    let base = 0x0000_0040_0000_0000;
    let count = DETACHED_TABLES_CAPACITY + 1;
    let mut frames = Vec::new();
    for slot in 0..count {
        let address = base + (slot as u64) * PageSize::Size2M.bytes();
        map_one::<E>(
            &mut harness,
            address,
            100 + slot as u64,
            PageFlags::user_rw(),
            PageSize::Size4K,
        );
        frames.push(address);
    }
    let mut detached = begin_removal(
        &harness,
        base,
        (frames.len() as u64) * PageSize::Size2M.bytes(),
    );
    for address in &frames {
        unmap_detached::<E>(&mut harness, *address, &mut detached);
    }
    assert_eq!(detached.len(), DETACHED_TABLES_CAPACITY);
    // The last table stayed attached when the bounded collection was full.
    let last = *frames.last().expect("last address");
    let last_table = leaf_table_phys::<_, E>(harness.root, &harness.phys, last, 0)
        .expect("last table stays attached");
    assert!(harness.alloc.is_allocated(last_table));
    assert!(
        !detached.contains_frame(last_table),
        "overflow table is not detached"
    );
    // Its frame cannot be reused; remapping reuses the attached table identity.
    map_one::<E>(
        &mut harness,
        last,
        250,
        PageFlags::user_rw(),
        PageSize::Size4K,
    );
    assert_eq!(
        leaf_table_phys::<_, E>(harness.root, &harness.phys, last, 0),
        Some(last_table)
    );
    let released = harness.with::<E, _>(|mapper| release_after_completion(mapper, detached));
    assert_eq!(released, DETACHED_TABLES_CAPACITY);
    // Finish the attached path through a fresh completion.
    let mut final_detached = begin_removal(&harness, last, FRAME);
    unmap_detached::<E>(&mut harness, last, &mut final_detached);
    let released = harness.with::<E, _>(|mapper| release_after_completion(mapper, final_detached));
    assert_eq!(released, 3);
    assert_eq!(harness.alloc.live(), 1, "root survives the capacity case");
}

fn run_repeated_map_unmap_conservation<E: Encoding + 'static>() {
    let mut harness = Harness::new(256);
    let base = 0x0000_0040_0000_0000;
    for round in 0..128u64 {
        let address = base + (round % 4) * PageSize::Size2M.bytes();
        map_one::<E>(
            &mut harness,
            address,
            100 + round,
            PageFlags::user_rw(),
            PageSize::Size4K,
        );
        let mut detached = begin_removal(&harness, address, FRAME);
        unmap_detached::<E>(&mut harness, address, &mut detached);
        let released = harness.with::<E, _>(|mapper| release_after_completion(mapper, detached));
        if released != 0 {
            assert_eq!(released, 3);
        }
    }
    assert_eq!(
        harness.alloc.live(),
        1,
        "only the root remains after completed map/unmap churn"
    );
}

fn run_link_transition_failure<E: Encoding + 'static>() {
    let mut harness = Harness::new(64);
    let base = 0x0000_0040_0000_0000;
    let before = harness.alloc.live();
    harness.alloc.reject_link_at = Some(1);
    let result = harness.with::<E, _>(|mapper| {
        mapper.map(virt(base), phys(20), PageFlags::user_rw(), PageSize::Size4K)
    });
    assert_eq!(result, Err(MapError::OutOfFrames));
    assert_eq!(harness.alloc.linked_calls, 2);
    assert_eq!(harness.alloc.unlinked_calls, 1);
    assert_eq!(harness.alloc.free_unlinked_calls, 3);
    assert_eq!(harness.alloc.live(), before, "unpublished prefix unwound");
    assert!(
        harness
            .with::<E, _>(|mapper| mapper.translate(virt(base)))
            .is_none()
    );
}

#[test]
fn x86_64_link_transition_failure_unwinds_before_publication() {
    run_link_transition_failure::<X86_64Encoding>();
}

#[test]
fn aarch64_link_transition_failure_unwinds_before_publication() {
    run_link_transition_failure::<Aarch64Encoding>();
}

#[test]
fn x86_64_single_unmap_without_pruning() {
    run_single_unmap_without_pruning::<X86_64Encoding>();
}

#[test]
fn aarch64_single_unmap_without_pruning() {
    run_single_unmap_without_pruning::<Aarch64Encoding>();
}

#[test]
fn x86_64_single_unmap_with_pruning() {
    run_single_unmap_with_pruning::<X86_64Encoding>();
}

#[test]
fn aarch64_single_unmap_with_pruning() {
    run_single_unmap_with_pruning::<Aarch64Encoding>();
}

#[test]
fn x86_64_multi_level_pruning() {
    run_multi_level_pruning::<X86_64Encoding>();
}

#[test]
fn aarch64_multi_level_pruning() {
    run_multi_level_pruning::<Aarch64Encoding>();
}

#[test]
fn x86_64_range_unmap() {
    run_range_unmap::<X86_64Encoding>();
}

#[test]
fn aarch64_range_unmap() {
    run_range_unmap::<Aarch64Encoding>();
}

#[test]
fn x86_64_partial_range_failure() {
    run_partial_range_failure::<X86_64Encoding>();
}

#[test]
fn aarch64_partial_range_failure() {
    run_partial_range_failure::<Aarch64Encoding>();
}

#[test]
fn x86_64_mapping_replacement_keeps_tables() {
    run_mapping_replacement_keeps_tables::<X86_64Encoding>();
}

#[test]
fn aarch64_mapping_replacement_keeps_tables() {
    run_mapping_replacement_keeps_tables::<Aarch64Encoding>();
}

#[test]
fn x86_64_allocation_failure_cleanup() {
    run_allocation_failure_cleanup::<X86_64Encoding>();
}

#[test]
fn aarch64_allocation_failure_cleanup() {
    run_allocation_failure_cleanup::<Aarch64Encoding>();
}

#[test]
fn x86_64_capacity_exhaustion() {
    run_capacity_exhaustion::<X86_64Encoding>();
}

#[test]
fn aarch64_capacity_exhaustion() {
    run_capacity_exhaustion::<Aarch64Encoding>();
}

#[test]
fn x86_64_repeated_map_unmap_conservation() {
    run_repeated_map_unmap_conservation::<X86_64Encoding>();
}

#[test]
fn aarch64_repeated_map_unmap_conservation() {
    run_repeated_map_unmap_conservation::<Aarch64Encoding>();
}
