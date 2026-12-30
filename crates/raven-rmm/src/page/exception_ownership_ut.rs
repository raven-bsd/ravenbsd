// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! KM01-AR-07 host regressions for exceptional mapper ownership.
//!
//! These tests inject failures at every fallible mapper transition: table allocation, admission
//! rollback, publication and parent linking, plus unlink/restore failure during pruning. Each
//! physical frame must end in exactly one disposition: attached to the root, released through
//! construction unwind, or quarantined by identity.

extern crate std;

use super::*;
use crate::{FrameAllocator, MapError, PhysAddr, PhysMemory, TlbFlusher, VirtAddr};
use core::cell::RefCell;
use std::boxed::Box;
use std::collections::{BTreeMap, BTreeSet};
use std::vec::Vec;

const FRAME: u64 = 4096;
const ROOT: u64 = 1;
const BASE: u64 = 0x0000_0000_5000_0000;

struct FakePhys {
    memory: RefCell<Box<[u8]>>,
    lookups: RefCell<BTreeMap<u64, usize>>,
    fail_plan: RefCell<Vec<(u64, usize)>>,
}

impl FakePhys {
    fn new(frames: u64) -> Self {
        Self {
            memory: RefCell::new(std::vec![0u8; (frames * FRAME) as usize].into_boxed_slice()),
            lookups: RefCell::new(BTreeMap::new()),
            fail_plan: RefCell::new(Vec::new()),
        }
    }

    fn fail_once_at(&self, physical: u64, occurrence: usize) {
        self.fail_plan.borrow_mut().push((physical, occurrence));
    }

    fn lookup_count(&self, physical: u64) -> usize {
        self.lookups.borrow().get(&physical).copied().unwrap_or(0)
    }
}

impl PhysMemory for FakePhys {
    fn phys_to_virt(&self, phys: PhysAddr) -> *mut u8 {
        let physical = phys.0;
        assert!(physical.is_multiple_of(FRAME));
        let count = {
            let mut lookups = self.lookups.borrow_mut();
            let count = lookups.entry(physical).or_insert(0);
            *count = count.saturating_add(1);
            *count
        };
        let planned = {
            let mut plan = self.fail_plan.borrow_mut();
            plan.iter()
                .position(|&(target, occurrence)| target == physical && occurrence == count)
                .map(|index| plan.remove(index))
        };
        if planned.is_some() {
            return core::ptr::null_mut();
        }
        let index = usize::try_from(physical).expect("physical address fits host usize");
        // SAFETY: the arena is stable boxed storage borrowed for this call and bounds checked.
        let mut memory = self.memory.borrow_mut();
        assert!(index.saturating_add(FRAME as usize) <= memory.len());
        memory.as_mut_ptr().wrapping_add(index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Invalid,
    Construction,
    Admitted,
    Published,
    Detached,
    Quarantined,
}

#[derive(Debug)]
struct TestToken {
    frame: u64,
    phase: Phase,
}

impl Default for TestToken {
    fn default() -> Self {
        Self {
            frame: 0,
            phase: Phase::Invalid,
        }
    }
}

struct FakeAlloc {
    next: u64,
    limit: u64,
    allocated: BTreeSet<u64>,
    phases: BTreeMap<u64, Phase>,
    released: Vec<u64>,
    quarantined: BTreeSet<u64>,
    created: Vec<u64>,
    link_calls: usize,
    unlink_calls: usize,
    publish_calls: usize,
    fail_admit_at: Option<usize>,
    fail_rollback_at: Option<usize>,
    fail_publish_at: Option<usize>,
    fail_detach_frame: Option<u64>,
    fail_reattach_frame: Option<u64>,
}

impl FakeAlloc {
    fn new(limit: u64) -> Self {
        let mut allocated = BTreeSet::new();
        allocated.insert(ROOT);
        let mut phases = BTreeMap::new();
        phases.insert(ROOT, Phase::Published);
        Self {
            next: ROOT + 1,
            limit,
            allocated,
            phases,
            released: Vec::new(),
            quarantined: BTreeSet::new(),
            created: Vec::new(),
            link_calls: 0,
            unlink_calls: 0,
            publish_calls: 0,
            fail_admit_at: None,
            fail_rollback_at: None,
            fail_publish_at: None,
            fail_detach_frame: None,
            fail_reattach_frame: None,
        }
    }

    fn assert_partition(&self) {
        for frame in &self.created {
            let live = self.allocated.contains(frame);
            let released = self.released.contains(frame);
            let quarantined = self.quarantined.contains(frame);
            assert!(
                live ^ released,
                "frame {frame} must be allocated or released exactly once"
            );
            if quarantined {
                assert!(live, "quarantined frame {frame} must remain allocated");
            }
        }
    }
}

impl FrameAllocator for FakeAlloc {
    type Token = TestToken;

    fn allocate(&mut self) -> Option<PhysAddr> {
        let frame = self.next;
        if frame >= self.limit {
            return None;
        }
        self.next = self.next.saturating_add(1);
        assert!(self.allocated.insert(frame));
        self.phases.insert(frame, Phase::Published);
        Some(PhysAddr(frame * FRAME))
    }

    fn free(&mut self, frame: PhysAddr) {
        let number = frame.0 / FRAME;
        assert!(self.allocated.remove(&number), "double free {number}");
        self.released.push(number);
    }

    fn allocate_table(&mut self) -> Option<(PhysAddr, Self::Token)> {
        let frame = self.next;
        if frame >= self.limit {
            return None;
        }
        self.next = self.next.saturating_add(1);
        assert!(self.allocated.insert(frame));
        self.phases.insert(frame, Phase::Construction);
        self.created.push(frame);
        Some((
            PhysAddr(frame * FRAME),
            TestToken {
                frame,
                phase: Phase::Construction,
            },
        ))
    }

    fn free_unlinked(&mut self, frame: PhysAddr, token: Self::Token) {
        let number = frame.0 / FRAME;
        assert_eq!(token.frame, number, "foreign construction token");
        assert_eq!(
            token.phase,
            Phase::Construction,
            "non-construction token {number} reached free_unlinked"
        );
        assert!(self.phases.remove(&number).is_some());
        self.free(frame);
    }

    fn table_linked(
        &mut self,
        frame: PhysAddr,
        token: Self::Token,
    ) -> Result<Self::Token, (PhysAddr, Self::Token)> {
        let number = frame.0 / FRAME;
        assert_eq!(token.frame, number);
        assert_eq!(token.phase, Phase::Construction);
        let call = self.link_calls;
        self.link_calls = self.link_calls.saturating_add(1);
        if self.fail_admit_at == Some(call) {
            return Err((frame, token));
        }
        self.phases.insert(number, Phase::Admitted);
        Ok(TestToken {
            frame: number,
            phase: Phase::Admitted,
        })
    }

    fn table_unlinked(
        &mut self,
        frame: PhysAddr,
        token: Self::Token,
    ) -> Result<Self::Token, (PhysAddr, Self::Token)> {
        let number = frame.0 / FRAME;
        assert_eq!(token.frame, number);
        assert_eq!(token.phase, Phase::Admitted);
        let call = self.unlink_calls;
        self.unlink_calls = self.unlink_calls.saturating_add(1);
        if self.fail_rollback_at == Some(call) {
            return Err((frame, token));
        }
        self.phases.insert(number, Phase::Construction);
        Ok(TestToken {
            frame: number,
            phase: Phase::Construction,
        })
    }

    fn table_published(&mut self, frame: PhysAddr, token: Self::Token) -> bool {
        let number = frame.0 / FRAME;
        assert_eq!(token.frame, number);
        assert_eq!(token.phase, Phase::Admitted);
        let call = self.publish_calls;
        self.publish_calls = self.publish_calls.saturating_add(1);
        if self.fail_publish_at == Some(call) {
            return false;
        }
        self.phases.insert(number, Phase::Published);
        true
    }

    fn table_detached(&mut self, frame: PhysAddr) -> Option<Self::Token> {
        let number = frame.0 / FRAME;
        if self.fail_detach_frame == Some(number) {
            return None;
        }
        if self.phases.get(&number) != Some(&Phase::Published) {
            return None;
        }
        self.phases.insert(number, Phase::Detached);
        Some(TestToken {
            frame: number,
            phase: Phase::Detached,
        })
    }

    fn table_reattached(&mut self, frame: PhysAddr, token: Self::Token) -> bool {
        let number = frame.0 / FRAME;
        assert_eq!(token.frame, number);
        if self.fail_reattach_frame == Some(number) {
            return false;
        }
        if token.phase != Phase::Detached || self.phases.get(&number) != Some(&Phase::Detached) {
            return false;
        }
        self.phases.insert(number, Phase::Published);
        true
    }

    fn quarantine_table(&mut self, frame: PhysAddr) {
        let number = frame.0 / FRAME;
        assert!(
            self.allocated.contains(&number),
            "quarantine of unallocated frame {number}"
        );
        assert!(
            !self.released.contains(&number),
            "quarantine of already released frame {number}"
        );
        assert!(
            self.quarantined.insert(number),
            "frame {number} quarantined twice"
        );
        self.phases.insert(number, Phase::Quarantined);
    }
}

struct FakeTlb;

impl TlbFlusher for FakeTlb {
    fn flush(&mut self, _virt: VirtAddr) {}

    fn flush_all(&mut self) {}
}

struct Harness {
    phys: FakePhys,
    alloc: FakeAlloc,
    tlb: FakeTlb,
}

impl Harness {
    fn new(frames: u64) -> Self {
        Self {
            phys: FakePhys::new(frames),
            alloc: FakeAlloc::new(frames),
            tlb: FakeTlb,
        }
    }

    fn map(&mut self, address: u64, physical: u64) -> Result<(), MapError> {
        let mut mapper = Mapper::new(
            PhysAddr(ROOT * FRAME),
            &mut self.alloc,
            &self.phys,
            &mut self.tlb,
        )
        .expect("root");
        mapper.map(
            VirtAddr::new(address).expect("canonical"),
            PhysAddr(physical * FRAME),
            PageFlags::kernel_rw(),
            PageSize::Size4K,
        )
    }
}

#[test]
fn admission_failure_releases_only_never_published_tables() {
    let mut harness = Harness::new(64);
    harness.alloc.fail_admit_at = Some(1);
    let result = harness.map(BASE, 40);
    assert_eq!(result, Err(MapError::OutOfFrames));
    assert_eq!(harness.alloc.created.len(), 3);
    assert_eq!(harness.alloc.released.len(), 3);
    assert!(harness.alloc.quarantined.is_empty());
    assert_eq!(
        harness.alloc.allocated,
        BTreeSet::from([ROOT]),
        "only the root remains allocated"
    );
    harness.alloc.assert_partition();
}

#[test]
fn admission_rollback_rejection_preserves_the_admitted_frame_identity() {
    let mut harness = Harness::new(64);
    harness.alloc.fail_admit_at = Some(1);
    harness.alloc.fail_rollback_at = Some(0);
    let result = harness.map(BASE, 40);
    assert_eq!(result, Err(MapError::OutOfFrames));
    assert_eq!(harness.alloc.created.len(), 3);
    let failed_rollback = harness.alloc.created[0];
    assert_eq!(
        harness.alloc.quarantined,
        BTreeSet::from([failed_rollback]),
        "the admitted frame whose rollback was refused must be quarantined"
    );
    assert_eq!(
        harness.alloc.released,
        std::vec![harness.alloc.created[1], harness.alloc.created[2]],
        "the failed admission and untouched construction frames stay releasable"
    );
    assert!(harness.alloc.allocated.contains(&failed_rollback));
    harness.alloc.assert_partition();
}

#[test]
fn publication_failure_quarantines_every_consumed_admission_frame() {
    for fail_at in 0..3usize {
        let mut harness = Harness::new(64);
        harness.alloc.fail_publish_at = Some(fail_at);
        let result = harness.map(BASE, 40);
        assert_eq!(result, Err(MapError::OutOfFrames));
        assert_eq!(
            harness.alloc.created.len(),
            3,
            "mapping a 4 KiB leaf allocates three intermediate tables"
        );
        let expected: BTreeSet<u64> = harness.alloc.created.iter().copied().collect();
        assert_eq!(
            harness.alloc.quarantined, expected,
            "every frame entering publication must preserve its identity when publication fails"
        );
        assert!(harness.alloc.released.is_empty());
        harness.alloc.assert_partition();
    }
}

#[test]
fn failed_parent_link_after_partial_publication_quarantines_every_new_frame() {
    let mut harness = Harness::new(64);
    // The second intermediate table is the parent of the following link. After a successful
    // map, its fourth lookup is the link publication; failing it triggers rollback of the
    // root->first-child link and must not lose any of the three new table identities.
    let parent = ROOT + 1;
    // The second intermediate table is the parent of the second parent link. Mapping performs
    // four lookups of that frame before the link publication: zeroing, child walk, preflight and
    // the first parent link (root -> first child does not touch it). Failing its fourth lookup
    // fails the second link after the first link has already been published.
    let parent_occurrence = 4usize;
    harness.phys.fail_once_at(parent * FRAME, parent_occurrence);
    let result = harness.map(BASE, 40);
    assert_eq!(result, Err(MapError::OutOfFrames));
    assert_eq!(harness.alloc.created.len(), 3);
    let expected: BTreeSet<u64> = harness.alloc.created.iter().copied().collect();
    assert_eq!(
        harness.alloc.quarantined, expected,
        "all published-but-unlinked frames must be quarantined"
    );
    assert!(harness.alloc.released.is_empty());
    let mut mapper = Mapper::new(
        PhysAddr(ROOT * FRAME),
        &mut harness.alloc,
        &harness.phys,
        &mut harness.tlb,
    )
    .expect("root");
    assert!(
        mapper
            .translate(VirtAddr::new(BASE).expect("canonical"))
            .is_none(),
        "failed mapping must not remain reachable"
    );
    harness.alloc.assert_partition();
}

#[test]
fn failed_link_rollback_clear_keeps_the_reachable_prefix_attached() {
    let mut harness = Harness::new(64);
    // Fail the second parent link (parent = first new table, fourth lookup) and then fail
    // the rollback clear of the root link (root fourth lookup). The first new table is still
    // reachable from the root and must remain attached, not independently quarantined.
    harness.phys.fail_once_at((ROOT + 1) * FRAME, 4);
    harness.phys.fail_once_at(ROOT * FRAME, 4);
    let result = harness.map(BASE, 40);
    assert_eq!(result, Err(MapError::OutOfFrames));
    assert_eq!(harness.alloc.created.len(), 3);
    let attached = harness.alloc.created[0];
    let unlinked: BTreeSet<u64> = harness.alloc.created[1..].iter().copied().collect();
    assert_eq!(
        harness.alloc.quarantined, unlinked,
        "only frames proven unlinked from the root may enter independent quarantine"
    );
    assert!(
        !harness.alloc.quarantined.contains(&attached),
        "the still-linked prefix must not be quarantined simultaneously"
    );
    assert!(harness.alloc.allocated.contains(&attached));
    let root = PageTable::new(PhysAddr(ROOT * FRAME), 3);
    let index = root.index_of(VirtAddr::new(BASE).expect("canonical"));
    let entry = root
        .entry_acquire(&harness.phys, index)
        .expect("root still readable");
    assert!(
        crate::X86_64Encoding::is_table(entry.raw(), 3)
            && entry.address() == PhysAddr(attached * FRAME),
        "the attached prefix must remain reachable from the live root"
    );
    // Subsequent root destruction must detach the still-reachable prefix exactly once and must
    // refuse to detach any of the independently quarantined frames.
    let detached = harness
        .alloc
        .table_detached(PhysAddr(attached * FRAME))
        .expect("reachable prefix remains owned by the root");
    assert_eq!(detached.phase, Phase::Detached);
    assert_eq!(harness.alloc.phases.get(&attached), Some(&Phase::Detached));
    for frame in &unlinked {
        assert!(
            harness
                .alloc
                .table_detached(PhysAddr(*frame * FRAME))
                .is_none(),
            "quarantined frame {frame} cannot later transition to detached"
        );
        assert_eq!(harness.alloc.phases.get(frame), Some(&Phase::Quarantined));
    }
    harness.alloc.assert_partition();
}

#[test]
fn fresh_rollback_clear_failure_reports_incomplete_and_keeps_the_leaf() {
    let mut harness = Harness::new(64);
    // Pre-map the second page so the fresh transaction installs page 0 and then fails page 1
    // with AlreadyMapped. The fresh rollback must detect the failed clear of page 0, return
    // RollbackIncomplete and leave the still-valid leaf mapped for caller containment.
    harness.map(BASE + FRAME, 41).expect("pre-map page 1");
    let leaf_table = *harness.alloc.created.last().expect("leaf table");
    assert_eq!(harness.alloc.created.len(), 3);
    // Page 0 install: locate path + leaf set; page 1 conflict: locate path + read leaf; rollback
    // locate path + clear leaf. The clear is the seventh lookup of the leaf table after map.
    let clear_occurrence = harness.phys.lookup_count(leaf_table * FRAME) + 5;
    harness
        .phys
        .fail_once_at(leaf_table * FRAME, clear_occurrence);
    let result = {
        let mut mapper = Mapper::new(
            PhysAddr(ROOT * FRAME),
            &mut harness.alloc,
            &harness.phys,
            &mut harness.tlb,
        )
        .expect("root");
        mapper.map_fresh_pages(
            VirtAddr::new(BASE).expect("canonical"),
            &[PhysAddr(40 * FRAME), PhysAddr(41 * FRAME)],
            PageFlags::kernel_rw(),
        )
    };
    assert_eq!(result, Err(MapError::RollbackIncomplete));
    let mut mapper = Mapper::new(
        PhysAddr(ROOT * FRAME),
        &mut harness.alloc,
        &harness.phys,
        &mut harness.tlb,
    )
    .expect("root");
    assert_eq!(
        mapper.translate(VirtAddr::new(BASE).expect("canonical")),
        Some((
            PhysAddr(40 * FRAME),
            PageFlags::kernel_rw(),
            PageSize::Size4K
        )),
        "the unreverted leaf must remain represented for caller containment"
    );
    assert_eq!(
        mapper.translate(VirtAddr::new(BASE + FRAME).expect("canonical")),
        Some((
            PhysAddr(41 * FRAME),
            PageFlags::kernel_rw(),
            PageSize::Size4K
        ))
    );
}

#[test]
fn fresh_recorded_outcomes_classify_cleared_and_preexisting_frames() {
    let mut harness = Harness::new(64);
    harness.map(BASE + FRAME, 41).expect("pre-map page 1");
    let mut outcomes = [FreshFrameOutcome::NeverInstalled; 2];
    let result = {
        let mut mapper = Mapper::new(
            PhysAddr(ROOT * FRAME),
            &mut harness.alloc,
            &harness.phys,
            &mut harness.tlb,
        )
        .expect("root");
        mapper.map_fresh_pages_recorded(
            VirtAddr::new(BASE).expect("canonical"),
            &[PhysAddr(40 * FRAME), PhysAddr(41 * FRAME)],
            PageFlags::kernel_rw(),
            &mut outcomes,
        )
    };
    assert_eq!(result, Err(MapError::AlreadyMapped));
    assert_eq!(
        outcomes,
        [FreshFrameOutcome::Cleared, FreshFrameOutcome::PreExisting],
        "a fully proven rollback distinguishes the cleared caller frame from the pre-existing leaf"
    );
    let mut mapper = Mapper::new(
        PhysAddr(ROOT * FRAME),
        &mut harness.alloc,
        &harness.phys,
        &mut harness.tlb,
    )
    .expect("root");
    assert!(
        mapper
            .translate(VirtAddr::new(BASE).expect("canonical"))
            .is_none()
    );
    assert_eq!(
        mapper
            .translate(VirtAddr::new(BASE + FRAME).expect("canonical"))
            .map(|(physical, _, _)| physical),
        Some(PhysAddr(41 * FRAME)),
        "the pre-existing leaf must stay untouched"
    );
}

#[test]
fn fresh_recorded_outcomes_report_partial_clear_and_never_installed_frames() {
    let mut harness = Harness::new(64);
    harness.map(BASE + 2 * FRAME, 42).expect("pre-map page 2");
    let leaf_table = *harness.alloc.created.last().expect("leaf table");
    // Page 0 install: leaf read + write (#1, #2). Page 1 install: leaf read + write (#3, #4).
    // Page 2 conflict: leaf read (#5). Rollback page 0: leaf read + clear write + empty-table
    // probe (#6, #7, #8). Rollback page 1: leaf read (#9), then fail its clear write (#10).
    let fail_at = harness.phys.lookup_count(leaf_table * FRAME) + 10;
    harness.phys.fail_once_at(leaf_table * FRAME, fail_at);
    let mut outcomes = [FreshFrameOutcome::NeverInstalled; 3];
    let result = {
        let mut mapper = Mapper::new(
            PhysAddr(ROOT * FRAME),
            &mut harness.alloc,
            &harness.phys,
            &mut harness.tlb,
        )
        .expect("root");
        mapper.map_fresh_pages_recorded(
            VirtAddr::new(BASE).expect("canonical"),
            &[
                PhysAddr(40 * FRAME),
                PhysAddr(41 * FRAME),
                PhysAddr(43 * FRAME),
            ],
            PageFlags::kernel_rw(),
            &mut outcomes,
        )
    };
    assert_eq!(result, Err(MapError::RollbackIncomplete));
    assert_eq!(
        outcomes,
        [
            FreshFrameOutcome::Cleared,
            FreshFrameOutcome::Unresolved,
            FreshFrameOutcome::PreExisting
        ],
        "partial rollback must distinguish cleared, unresolved and pre-existing slots"
    );
    let mut mapper = Mapper::new(
        PhysAddr(ROOT * FRAME),
        &mut harness.alloc,
        &harness.phys,
        &mut harness.tlb,
    )
    .expect("root");
    assert!(
        mapper
            .translate(VirtAddr::new(BASE).expect("canonical"))
            .is_none()
    );
    assert_eq!(
        mapper
            .translate(VirtAddr::new(BASE + FRAME).expect("canonical"))
            .map(|(physical, _, _)| physical),
        Some(PhysAddr(41 * FRAME)),
        "the uncleared caller leaf remains represented for durable containment"
    );
    assert_eq!(
        mapper
            .translate(VirtAddr::new(BASE + 2 * FRAME).expect("canonical"))
            .map(|(physical, _, _)| physical),
        Some(PhysAddr(42 * FRAME)),
        "the pre-existing leaf is not ours and stays untouched"
    );
}

#[test]
fn translate_checked_distinguishes_unreadable_absent_and_present() {
    let mut harness = Harness::new(64);
    harness.map(BASE, 40).expect("map");
    let leaf_table = *harness.alloc.created.last().expect("leaf table");
    let absent = BASE + FRAME;
    let present = {
        let mut mapper = Mapper::new(
            PhysAddr(ROOT * FRAME),
            &mut harness.alloc,
            &harness.phys,
            &mut harness.tlb,
        )
        .expect("root");
        assert_eq!(
            mapper.translate_checked(VirtAddr::new(absent).expect("canonical")),
            Ok(None)
        );
        mapper
            .translate_checked(VirtAddr::new(BASE).expect("canonical"))
            .expect("readable present")
            .expect("present leaf")
    };
    assert_eq!(present.0, PhysAddr(40 * FRAME));
    let unreadable_occurrence = harness.phys.lookup_count(leaf_table * FRAME) + 1;
    harness
        .phys
        .fail_once_at(leaf_table * FRAME, unreadable_occurrence);
    let mut mapper = Mapper::new(
        PhysAddr(ROOT * FRAME),
        &mut harness.alloc,
        &harness.phys,
        &mut harness.tlb,
    )
    .expect("root");
    assert_eq!(
        mapper.translate_checked(VirtAddr::new(BASE).expect("canonical")),
        Err(MapError::UnreadableTable)
    );
    assert_eq!(
        mapper
            .translate_checked(VirtAddr::new(BASE).expect("canonical"))
            .expect("readable again")
            .map(|entry| entry.0),
        Some(PhysAddr(40 * FRAME))
    );
}

#[test]
fn failed_unlink_restoration_during_prune_quarantines_the_unlinked_child() {
    let mut harness = Harness::new(64);
    harness.map(BASE, 40).expect("initial map");
    let frames: Vec<u64> = harness.alloc.created.clone();
    assert_eq!(frames.len(), 3);
    let leaf_table = frames[2];
    let parent_table = frames[1];
    // Pruning the empty leaf table calls table_detached first. Refuse that transition, then
    // fail the next parent write (the restore) so the unlinked child has no attached owner.
    harness.alloc.fail_detach_frame = Some(leaf_table);
    let before = harness.phys.lookup_count(parent_table * FRAME);
    // Locate reads the parent once, the prune walk reads it again, clears the child entry once,
    // and finally attempts the failed restoration write: four lookups after the initial map.
    let restore_occurrence = before + 4;
    harness
        .phys
        .fail_once_at(parent_table * FRAME, restore_occurrence);
    let mut detached =
        DetachedTables::begin_removal(PhysAddr(ROOT * FRAME), 1, BASE, FRAME).expect("binding");
    let result = {
        let mut mapper = Mapper::with_identity(
            PhysAddr(ROOT * FRAME),
            1,
            &mut harness.alloc,
            &harness.phys,
            &mut harness.tlb,
        )
        .expect("root");
        mapper.unmap_retiring(VirtAddr::new(BASE).expect("canonical"), &mut detached)
    };
    assert_eq!(result, Ok(PhysAddr(40 * FRAME)));
    assert!(
        detached.is_failed(),
        "unpreserved/unlinked prune failure must mark the collection terminal"
    );
    assert_eq!(
        harness.alloc.quarantined,
        BTreeSet::from([leaf_table]),
        "the unlinked table identity must be quarantined after failed restore"
    );
    assert!(harness.alloc.allocated.contains(&leaf_table));
    harness.alloc.assert_partition();
}
