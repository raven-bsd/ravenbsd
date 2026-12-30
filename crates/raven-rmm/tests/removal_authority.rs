// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host regressions for bound table-removal ownership on the production mapper interface.

use std::cell::UnsafeCell;
use std::collections::BTreeSet;

use raven_rmm::{
    FrameAllocator, MapError, Mapper, PageFlags, PageSize, PhysAddr, PhysMemory, TlbFlusher,
    VirtAddr,
};

const FRAME: u64 = 4096;
const ARENA_FRAMES: u64 = 4096;
const BASE: u64 = 0x0000_0040_0000_0000;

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
        // SAFETY: the arena is a stable boxed slice and UnsafeCell allows writes through a
        // shared reference; the physical address was bounds checked above.
        unsafe { (*self.memory.get()).as_mut_ptr().add(phys.0 as usize) }
    }
}

struct FakeAlloc {
    next: u64,
    limit: u64,
    free: Vec<u64>,
    allocated: BTreeSet<u64>,
}

impl FakeAlloc {
    fn new(limit: u64) -> Self {
        Self {
            next: 1,
            limit,
            free: Vec::new(),
            allocated: BTreeSet::new(),
        }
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
        assert!(self.allocated.insert(frame));
        Some(PhysAddr(frame * FRAME))
    }

    fn free(&mut self, frame: PhysAddr) {
        assert!(frame.0.is_multiple_of(FRAME));
        assert!(self.allocated.remove(&(frame.0 / FRAME)));
        self.free.push(frame.0 / FRAME);
    }
}

#[derive(Default)]
struct FakeTlb;

impl TlbFlusher for FakeTlb {
    fn flush(&mut self, _virt: VirtAddr) {}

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
            tlb: FakeTlb,
            root,
        }
    }

    fn map(&mut self, address: u64, frame: u64) {
        let mut mapper =
            Mapper::new(self.root, &mut self.alloc, &self.phys, &mut self.tlb).unwrap();
        mapper
            .map(
                VirtAddr::new_raw(address).unwrap(),
                PhysAddr(frame * FRAME),
                PageFlags::user_rw(),
                PageSize::Size4K,
            )
            .unwrap();
    }

    fn translate(&mut self, address: u64) -> Option<PhysAddr> {
        let mut mapper =
            Mapper::new(self.root, &mut self.alloc, &self.phys, &mut self.tlb).unwrap();
        mapper
            .translate(VirtAddr::new_raw(address).unwrap())
            .map(|(physical, _, _)| physical)
    }

    fn unmap_retiring(
        &mut self,
        address: u64,
        detached: &mut raven_rmm::DetachedTables,
    ) -> Result<PhysAddr, MapError> {
        let identity = detached.identity();
        let mut mapper = Mapper::with_identity(
            self.root,
            identity,
            &mut self.alloc,
            &self.phys,
            &mut self.tlb,
        )
        .unwrap();
        mapper.unmap_retiring(VirtAddr::new_raw(address).unwrap(), detached)
    }

    fn unmap_retiring_as(
        &mut self,
        address: u64,
        identity: u64,
        detached: &mut raven_rmm::DetachedTables,
    ) -> Result<PhysAddr, MapError> {
        let mut mapper = Mapper::with_identity(
            self.root,
            identity,
            &mut self.alloc,
            &self.phys,
            &mut self.tlb,
        )
        .unwrap();
        mapper.unmap_retiring(VirtAddr::new_raw(address).unwrap(), detached)
    }
}

#[test]
fn removal_is_bound_before_detachment_and_rejects_wrong_root_or_range() {
    let mut harness = Harness::new(256);
    harness.map(BASE, 20);

    let mut detached =
        raven_rmm::DetachedTables::begin_removal(harness.root, 7, BASE, 2 * FRAME).unwrap();
    assert!(detached.is_bound());
    assert!(!detached.is_sealed());
    assert_eq!(detached.root(), Some(harness.root));
    assert_eq!(detached.identity(), 7);
    assert_eq!(detached.declared_range(), Some((BASE, 2 * FRAME)));
    assert_eq!(detached.removed_range(), None);
    let first = harness.unmap_retiring(BASE, &mut detached).unwrap();
    assert_eq!(first, PhysAddr(20 * FRAME));
    assert_eq!(detached.len(), 3);
    assert_eq!(detached.removed_range(), Some((BASE, FRAME)));
    assert_eq!(detached.completion_range(), Some((BASE, FRAME)));

    harness.map(BASE + FRAME, 21);
    let mut wrong_root =
        raven_rmm::DetachedTables::begin_removal(PhysAddr(harness.root.0 + FRAME), 7, BASE, FRAME)
            .unwrap();
    assert_eq!(
        harness.unmap_retiring(BASE + FRAME, &mut wrong_root),
        Err(MapError::RemovalBinding)
    );
    assert!(harness.translate(BASE + FRAME).is_some());

    let mut wrong_range =
        raven_rmm::DetachedTables::begin_removal(harness.root, 7, BASE + 2 * FRAME, FRAME).unwrap();
    assert_eq!(
        harness.unmap_retiring(BASE + FRAME, &mut wrong_range),
        Err(MapError::RemovalBinding)
    );
    assert!(harness.translate(BASE + FRAME).is_some());

    let mut unbound = raven_rmm::DetachedTables::empty();
    assert_eq!(
        harness.unmap_retiring(BASE + FRAME, &mut unbound),
        Err(MapError::RemovalBinding)
    );
    assert!(harness.translate(BASE + FRAME).is_some());
}

#[test]
fn sealed_removal_rejects_further_detachment_and_is_consumed_once() {
    let mut harness = Harness::new(256);
    harness.map(BASE, 20);
    let mut detached =
        raven_rmm::DetachedTables::begin_removal(harness.root, 7, BASE, 2 * FRAME).unwrap();
    harness.unmap_retiring(BASE, &mut detached).unwrap();
    assert!(detached.seal());
    assert!(detached.is_sealed());
    harness.map(BASE + FRAME, 21);
    assert_eq!(
        harness.unmap_retiring(BASE + FRAME, &mut detached),
        Err(MapError::RemovalBinding)
    );
    assert!(harness.translate(BASE + FRAME).is_some());

    let frames = detached
        .consume(|frames| frames.to_vec())
        .expect("sealed collection");
    assert_eq!(frames.len(), 3);
    assert!(frames.iter().all(|frame| frame.0 != 0));
}

#[test]
fn completion_scope_records_only_actually_removed_pages() {
    let mut harness = Harness::new(256);
    harness.map(BASE, 20);
    harness.map(BASE + FRAME, 21);
    harness.map(BASE + 2 * FRAME, 22);
    let mut detached =
        raven_rmm::DetachedTables::begin_removal(harness.root, 9, BASE, 4 * FRAME).unwrap();
    harness.unmap_retiring(BASE + FRAME, &mut detached).unwrap();
    assert_eq!(detached.declared_range(), Some((BASE, 4 * FRAME)));
    assert_eq!(detached.removed_range(), Some((BASE + FRAME, FRAME)));
    assert_eq!(detached.completion_range(), Some((BASE + FRAME, FRAME)));
    assert!(detached.seal());
    assert_eq!(detached.completion_range(), Some((BASE + FRAME, FRAME)));
}

#[test]
fn invalid_removal_bindings_fail_closed() {
    assert!(raven_rmm::DetachedTables::begin_removal(PhysAddr(0), 1, BASE, FRAME).is_none());
    assert!(raven_rmm::DetachedTables::begin_removal(PhysAddr(FRAME), 0, BASE, FRAME).is_none());
    assert!(
        raven_rmm::DetachedTables::begin_removal(PhysAddr(FRAME), 1, BASE + 1, FRAME).is_none()
    );
    assert!(raven_rmm::DetachedTables::begin_removal(PhysAddr(FRAME), 1, BASE, 0).is_none());
    assert!(
        raven_rmm::DetachedTables::begin_removal(PhysAddr(FRAME), 1, u64::MAX - FRAME, 2 * FRAME)
            .is_none()
    );
    let mut empty = raven_rmm::DetachedTables::empty();
    assert!(!empty.is_bound());
    assert!(!empty.seal());
}

#[test]
fn unrelated_removals_keep_distinct_frame_sets() {
    let stride = PageSize::Size1G.bytes();
    let mut harness = Harness::new(256);
    harness.map(BASE, 20);
    harness.map(BASE + stride, 21);
    let mut first = raven_rmm::DetachedTables::begin_removal(harness.root, 1, BASE, FRAME).unwrap();
    let mut second =
        raven_rmm::DetachedTables::begin_removal(harness.root, 2, BASE + stride, FRAME).unwrap();
    harness.unmap_retiring(BASE, &mut first).unwrap();
    harness.unmap_retiring(BASE + stride, &mut second).unwrap();
    assert!(first.seal());
    assert!(second.seal());
    let first_frames = first
        .consume(|frames| frames.to_vec())
        .expect("sealed collection");
    let second_frames = second
        .consume(|frames| frames.to_vec())
        .expect("sealed collection");
    // The shared PDPT stays attached for the sibling mapping; the second removal detaches it.
    assert_eq!(first_frames.len(), 2);
    assert_eq!(second_frames.len(), 3);
    assert!(
        first_frames
            .iter()
            .all(|frame| !second_frames.contains(frame))
    );
}

#[test]
fn range_removal_rejects_foreign_scope_before_any_leaf_and_records_prefix_on_partial_error() {
    let mut harness = Harness::new(256);
    harness.map(BASE, 20);
    harness.map(BASE + FRAME, 21);

    let mut wrong_range =
        raven_rmm::DetachedTables::begin_removal(harness.root, 3, BASE, FRAME).unwrap();
    {
        let mut mapper = Mapper::with_identity(
            harness.root,
            3,
            &mut harness.alloc,
            &harness.phys,
            &mut harness.tlb,
        )
        .unwrap();
        assert_eq!(
            mapper.unmap_range_retiring(
                VirtAddr::new_raw(BASE).unwrap(),
                2 * FRAME,
                &mut wrong_range,
            ),
            Err(MapError::RemovalBinding)
        );
    }
    assert!(wrong_range.is_empty());
    assert_eq!(wrong_range.removed_range(), None);
    assert!(harness.translate(BASE).is_some());
    assert!(harness.translate(BASE + FRAME).is_some());

    let mut partial =
        raven_rmm::DetachedTables::begin_removal(harness.root, 3, BASE, 4 * FRAME).unwrap();
    {
        let mut mapper = Mapper::with_identity(
            harness.root,
            3,
            &mut harness.alloc,
            &harness.phys,
            &mut harness.tlb,
        )
        .unwrap();
        assert_eq!(
            mapper.unmap_range_retiring(VirtAddr::new_raw(BASE).unwrap(), 3 * FRAME, &mut partial,),
            Err(MapError::NotMapped)
        );
    }
    assert_eq!(partial.len(), 3);
    assert_eq!(partial.removed_range(), Some((BASE, 2 * FRAME)));
    assert_eq!(partial.completion_range(), Some((BASE, 2 * FRAME)));
    // A partial range failure is terminal: the failed owner cannot be sealed or consumed.
    assert!(!partial.seal());
    assert!(!partial.is_sealed());
    // The failed operation's collection cannot accept the unrelated tail either.
    harness.map(BASE + 2 * FRAME, 22);
    let mut second =
        raven_rmm::DetachedTables::begin_removal(harness.root, 3, BASE + 2 * FRAME, FRAME).unwrap();
    assert_eq!(
        harness.unmap_retiring(BASE + 2 * FRAME, &mut partial),
        Err(MapError::RemovalBinding)
    );
    assert!(partial.consume(|_| ()).is_none());
    assert_eq!(
        harness.unmap_retiring(BASE + 2 * FRAME, &mut second),
        Ok(PhysAddr(22 * FRAME))
    );
    assert!(second.seal());
    assert!(second.consume(|frames| frames.len()).is_some());
}

#[test]
fn owner_kind_is_root_bound_and_cannot_be_relabelled() {
    let mut harness = Harness::new(256);
    harness.map(BASE, 20);
    let root_a = harness.root;
    let root_b = PhysAddr(root_a.0 + FRAME);
    let mut first = raven_rmm::DetachedTables::begin_removal(root_a, 11, BASE, FRAME).unwrap();
    let mut stale = raven_rmm::DetachedTables::begin_removal(root_a, 10, BASE, FRAME).unwrap();
    assert_eq!(first.root(), Some(root_a));
    assert_eq!(first.identity(), 11);
    assert_eq!(stale.identity(), 10);
    // The mapper's independent root-incarnation binding rejects a stale/foreign collection
    // before removing anything, even when the physical root and range match.
    assert_eq!(
        harness.unmap_retiring_as(BASE, 11, &mut stale),
        Err(MapError::RemovalBinding)
    );
    assert_eq!(
        harness.unmap_retiring_as(BASE, 0, &mut first),
        Err(MapError::RemovalBinding)
    );
    assert!(stale.is_empty());
    assert!(first.is_empty());
    assert!(harness.translate(BASE).is_some());
    // The second owner bound to a different root/incarnation/range cannot consume the first's
    // removal scope or mutate its sealed coverage.
    assert!(!first.is_sealed());
    let mut foreign = raven_rmm::DetachedTables::begin_removal(root_b, 11, BASE, FRAME).unwrap();
    assert_eq!(
        harness.unmap_retiring(BASE, &mut foreign),
        Err(MapError::RemovalBinding)
    );
    assert!(foreign.is_empty());
    assert!(harness.unmap_retiring_as(BASE, 11, &mut first).is_ok());
    assert!(first.seal());
    assert_eq!(first.removed_range(), Some((BASE, FRAME)));
}

#[test]
fn page_only_retiring_removal_rejects_a_large_leaf_before_mutation() {
    let mut harness = Harness::new(4096);
    let address = BASE;
    let mut detector = raven_rmm::DetachedTables::begin_removal(
        harness.root,
        5,
        address,
        PageSize::Size2M.bytes(),
    )
    .unwrap();
    {
        let mut mapper = Mapper::with_identity(
            harness.root,
            5,
            &mut harness.alloc,
            &harness.phys,
            &mut harness.tlb,
        )
        .unwrap();
        mapper
            .map(
                VirtAddr::new_raw(address).unwrap(),
                PhysAddr(512 * FRAME),
                PageFlags::user_rw(),
                PageSize::Size2M,
            )
            .unwrap();
        assert_eq!(
            mapper.unmap_retiring(VirtAddr::new_raw(address).unwrap(), &mut detector),
            Err(MapError::HugePageConflict)
        );
    }
    assert!(detector.is_empty());
    assert_eq!(detector.removed_range(), None);
    assert!(harness.translate(address).is_some());
}

#[test]
fn unsealed_collection_exposes_no_frame_identities() {
    let mut harness = Harness::new(256);
    harness.map(BASE, 20);
    let mut unsealed =
        raven_rmm::DetachedTables::begin_removal(harness.root, 7, BASE, FRAME).unwrap();
    assert_eq!(
        harness.unmap_retiring(BASE, &mut unsealed),
        Ok(PhysAddr(20 * FRAME))
    );
    assert!(!unsealed.is_sealed());
    assert!(unsealed.consume(|_| ()).is_none());

    harness.map(BASE, 21);
    let mut sealed =
        raven_rmm::DetachedTables::begin_removal(harness.root, 8, BASE, FRAME).unwrap();
    assert_eq!(
        harness.unmap_retiring(BASE, &mut sealed),
        Ok(PhysAddr(21 * FRAME))
    );
    assert!(sealed.seal());
    assert_eq!(sealed.consume(|frames| frames.len()), Some(3));
}
