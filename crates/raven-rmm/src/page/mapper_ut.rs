// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the fresh-map transaction and the live-mapping invalidation path.

extern crate std;

use super::*;
use crate::{FrameAllocator, MapError, PhysAddr, PhysMemory, TlbFlusher, VirtAddr};
use core::cell::{Cell, UnsafeCell};
use std::boxed::Box;
use std::collections::BTreeSet;
use std::vec::Vec;

const FRAME: u64 = 4096;
const ROOT_FRAME: u64 = 1;

struct FakePhys {
    memory: UnsafeCell<Box<[u8]>>,
    frames: u64,
    lookups: Cell<usize>,
}

impl FakePhys {
    fn new(frames: u64) -> Self {
        Self {
            memory: UnsafeCell::new(std::vec![0u8; (frames * FRAME) as usize].into_boxed_slice()),
            frames,
            lookups: Cell::new(0),
        }
    }
}

impl PhysMemory for FakePhys {
    fn phys_to_virt(&self, phys: PhysAddr) -> *mut u8 {
        self.lookups.set(self.lookups.get() + 1);
        assert!(phys.0.is_multiple_of(FRAME));
        assert!(phys.0 / FRAME < self.frames);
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
}

impl FakeAlloc {
    fn new(limit: u64) -> Self {
        Self {
            next: ROOT_FRAME,
            limit,
            free: Vec::new(),
            allocated: BTreeSet::new(),
        }
    }

    fn live(&self) -> usize {
        self.allocated.len()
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
}

#[derive(Default)]
struct FakeTlb {
    pages: Vec<u64>,
    ranges: Vec<(u64, u64)>,
    all: u32,
}

impl TlbFlusher for FakeTlb {
    fn flush(&mut self, virt: VirtAddr) {
        self.pages.push(virt.data());
    }

    fn flush_range(&mut self, start: VirtAddr, len: u64) {
        self.ranges.push((start.data(), len));
    }

    fn flush_all(&mut self) {
        self.all += 1;
    }
}

/// A backend without a range instruction: only the trait's per-page fallback.
#[derive(Default)]
struct PageTlb {
    pages: Vec<u64>,
}

impl TlbFlusher for PageTlb {
    fn flush(&mut self, virt: VirtAddr) {
        self.pages.push(virt.data());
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
        let phys = FakePhys::new(limit.max(2));
        let mut alloc = FakeAlloc::new(limit);
        let root = alloc.allocate().expect("root frame");
        Self {
            phys,
            alloc,
            tlb: FakeTlb::default(),
            root,
        }
    }

    fn with<R>(&mut self, f: impl FnOnce(&mut Mapper<'_, FakeAlloc, FakePhys, FakeTlb>) -> R) -> R {
        let mut mapper =
            Mapper::new(self.root, &mut self.alloc, &self.phys, &mut self.tlb).expect("valid root");
        f(&mut mapper)
    }

    fn with_page_tlb<R>(
        &mut self,
        tlb: &mut PageTlb,
        f: impl FnOnce(&mut Mapper<'_, FakeAlloc, FakePhys, PageTlb>) -> R,
    ) -> R {
        let mut mapper =
            Mapper::new(self.root, &mut self.alloc, &self.phys, tlb).expect("valid root");
        f(&mut mapper)
    }
}

fn virt(address: u64) -> VirtAddr {
    VirtAddr::new(address).expect("canonical test address")
}

fn phys(frame: u64) -> PhysAddr {
    PhysAddr(frame * FRAME)
}

#[test]
fn empty_table_scans_one_frame_and_observes_last_entry() {
    let h = Harness::new(4);
    let table = PageTable::new(h.root, 0);
    assert!(table.is_empty(&h.phys));
    assert_eq!(h.phys.lookups.get(), 1);
    assert!(table.set_entry(&h.phys, 511, Entry::from_raw(1)));
    assert!(!table.is_empty(&h.phys));
    struct Unmapped;
    impl PhysMemory for Unmapped {
        fn phys_to_virt(&self, _: PhysAddr) -> *mut u8 {
            core::ptr::null_mut()
        }
    }
    assert!(!table.is_empty(&Unmapped));
}

#[test]
fn resident_walk_resolves_each_leaf_table_once() {
    check_leaf_walk::<X86_64Encoding>();
    check_leaf_walk::<crate::page::encoding::Aarch64Encoding>();
}

fn check_leaf_walk<E: Encoding>() {
    let mut h = Harness::new(32);
    let mut m =
        Mapper::<_, _, _, E>::with_encoding(h.root, &mut h.alloc, &h.phys, &mut h.tlb).unwrap();
    // Two tables. Include pages outside the counted range on each side and a hole.
    let start = PageSize::Size2M.bytes();
    for i in 0..=515 {
        if i != 511 {
            m.map_unflushed(
                virt(start + i * FRAME),
                phys(16),
                PageFlags::kernel_rw(),
                PageSize::Size4K,
            )
            .unwrap();
        }
    }
    m.memory.lookups.set(0);
    assert_eq!(m.count_mapped_pages(virt(start + FRAME), 514 * FRAME), 513);
    // One root and one child, then at most one parent and leaf lookup per table.
    assert!(
        m.memory.lookups.get() <= 6,
        "{} table lookups",
        m.memory.lookups.get()
    );
    assert_eq!(m.count_mapped_pages(virt(start + 511 * FRAME), FRAME), 0);
    assert_eq!(m.count_mapped_pages(virt(start + 512 * FRAME), FRAME), 1);
    assert_eq!(m.count_mapped_pages(virt(start + 1), FRAME), 0);
    assert_eq!(m.count_mapped_pages(virt(start), FRAME + 1), 0);
    assert_eq!(m.count_mapped_pages(virt(start), u64::MAX), 0);
}

#[test]
fn resident_count_skips_holes_and_counts_partial_huge_pages() {
    check_resident_count::<X86_64Encoding>();
    check_resident_count::<crate::page::encoding::Aarch64Encoding>();
}

fn check_resident_count<E: Encoding>() {
    let mut harness = Harness::new(32);
    let mut mapper = Mapper::<_, _, _, E>::with_encoding(
        harness.root,
        &mut harness.alloc,
        &harness.phys,
        &mut harness.tlb,
    )
    .unwrap();
    let start = PageSize::Size2M.bytes();
    let huge = 2 * PageSize::Size1G.bytes();
    mapper
        .map_unflushed(
            virt(start),
            phys(16),
            PageFlags::kernel_rw(),
            PageSize::Size4K,
        )
        .unwrap();
    mapper
        .map_unflushed(
            virt(huge),
            PhysAddr(start),
            PageFlags::kernel_rw(),
            PageSize::Size2M,
        )
        .unwrap();
    mapper.memory.lookups.set(0);
    assert_eq!(
        mapper.count_mapped_pages(virt(start), huge + 3 * FRAME - start),
        4
    );
    assert!(
        mapper.memory.lookups.get() < 2048,
        "scanned the unmapped range"
    );
    assert_eq!(mapper.count_mapped_pages(virt(huge + FRAME), start), 511);
}

#[test]
fn fresh_range_publishes_once_and_maps_every_leaf() {
    let mut harness = Harness::new(128);
    let address = virt(0x0000_0000_5000_0000);
    let leaves = harness.with(|mapper| {
        mapper
            .map_fresh_range(address, phys(16), 4 * FRAME, PageFlags::kernel_rw())
            .expect("fresh range")
    });
    assert_eq!(leaves, 4);
    assert!(harness.tlb.pages.is_empty(), "no per-leaf invalidation");
    assert_eq!(
        harness.tlb.ranges.as_slice(),
        &[(address.data(), 4 * FRAME)]
    );
    for page in 0..4 {
        let mapped = virt(address.data() + page * FRAME);
        assert_eq!(
            harness.with(|mapper| mapper.translate(mapped)).unwrap().0,
            phys(16 + page)
        );
    }
}

#[test]
fn fresh_pages_maps_noncontiguous_frames_and_publishes_once() {
    let mut harness = Harness::new(128);
    let address = virt(0x0000_0000_6000_0000);
    let frames = [phys(20), phys(40), phys(60)];
    let leaves = harness.with(|mapper| {
        mapper
            .map_fresh_pages(address, &frames, PageFlags::kernel_rw())
            .expect("fresh pages")
    });
    assert_eq!(leaves, 3);
    assert!(harness.tlb.pages.is_empty(), "no per-leaf invalidation");
    assert_eq!(
        harness.tlb.ranges.as_slice(),
        &[(address.data(), 3 * FRAME)]
    );
    for (page, frame) in frames.iter().enumerate() {
        let mapped = virt(address.data() + page as u64 * FRAME);
        assert_eq!(
            harness.with(|mapper| mapper.translate(mapped)).unwrap().0,
            *frame
        );
    }
}

#[test]
fn fresh_pages_batch_publishes_one_range_invalidation() {
    let before = mapping_stats();
    let mut harness = Harness::new(128);
    let address = virt(0x0000_0000_7800_0000);
    let frames = [phys(16), phys(20), phys(24), phys(28)];
    let leaves = harness.with(|mapper| {
        mapper
            .map_fresh_pages(address, &frames, PageFlags::kernel_rw())
            .expect("fresh pages")
    });
    let after = mapping_stats();

    assert_eq!(leaves, 4);
    assert_eq!(
        after.fresh_leaves - before.fresh_leaves,
        4,
        "one fresh leaf per page"
    );
    assert_eq!(
        after.range_invalidations - before.range_invalidations,
        1,
        "the batch publishes with one range invalidation"
    );
    assert_eq!(
        after.page_invalidations - before.page_invalidations,
        0,
        "no per-leaf invalidation"
    );
}

#[test]
fn fresh_pages_counted_reports_its_own_publication() {
    let mut harness = Harness::new(128);
    let address = virt(0x0000_0000_7800_0000);
    let frames = [phys(16), phys(20), phys(24)];
    let mapped = harness.with(|mapper| {
        mapper
            .map_fresh_pages_counted(address, &frames, PageFlags::kernel_rw())
            .expect("fresh pages")
    });
    assert_eq!(mapped.leaves, 3);
    assert_eq!(
        mapped.publications,
        Publications {
            pages: 0,
            ranges: 1
        }
    );
    assert!(harness.tlb.pages.is_empty());
    assert_eq!(
        harness.tlb.ranges.as_slice(),
        &[(address.data(), 3 * FRAME)]
    );
}

#[test]
fn fresh_2m_range_uses_one_leaf_and_one_publish() {
    let mut harness = Harness::new(2048);
    let address = virt(0x0000_0000_4000_0000);
    let leaves = harness.with(|mapper| {
        mapper
            .map_fresh_range(
                address,
                phys(512),
                PageSize::Size2M.bytes(),
                PageFlags::kernel_rw(),
            )
            .expect("fresh 2 MiB range")
    });
    assert_eq!(leaves, 1);
    assert_eq!(
        harness.tlb.ranges.as_slice(),
        &[(address.data(), PageSize::Size2M.bytes())]
    );
    assert_eq!(
        harness.with(|mapper| mapper.translate(address)).unwrap().2,
        PageSize::Size2M
    );
}

#[test]
fn fresh_range_rolls_back_installed_leaves_on_conflict() {
    let mut harness = Harness::new(128);
    let boundary = 0x0000_0000_5000_0000u64;
    let first = virt(boundary - FRAME);
    let live = virt(boundary);
    harness.with(|mapper| {
        mapper
            .map(live, phys(80), PageFlags::kernel_rw(), PageSize::Size4K)
            .expect("live page")
    });
    harness.tlb.pages.clear();
    let baseline = harness.alloc.live();

    let result = harness
        .with(|mapper| mapper.map_fresh_range(first, phys(16), 2 * FRAME, PageFlags::kernel_rw()));
    assert_eq!(result, Err(MapError::AlreadyMapped));
    // Rollback removes the leaf but leaves the fresh intermediate table attached: no table
    // frame may return to the allocator without an architecture completion.
    assert!(
        harness.alloc.live() > baseline,
        "batch tables stay attached"
    );
    assert!(
        harness.with(|mapper| mapper.translate(first)).is_none(),
        "the installed leaf is removed"
    );
    assert_eq!(
        harness.with(|mapper| mapper.translate(live)).unwrap().0,
        phys(80)
    );
    assert!(harness.tlb.pages.is_empty());
    assert_eq!(harness.tlb.ranges.as_slice(), &[(first.data(), FRAME)]);
}

#[test]
fn fresh_pages_rolls_back_on_conflict() {
    let mut harness = Harness::new(128);
    let boundary = 0x0000_0000_6000_0000u64;
    let first = virt(boundary - FRAME);
    let live = virt(boundary);
    harness.with(|mapper| {
        mapper
            .map(live, phys(80), PageFlags::kernel_rw(), PageSize::Size4K)
            .expect("live page")
    });
    harness.tlb.pages.clear();
    let baseline = harness.alloc.live();

    let result = harness.with(|mapper| {
        mapper.map_fresh_pages(first, &[phys(16), phys(20)], PageFlags::kernel_rw())
    });
    assert_eq!(result, Err(MapError::AlreadyMapped));
    // Rollback keeps the fresh intermediate table attached until root destruction.
    assert!(
        harness.alloc.live() > baseline,
        "batch tables stay attached"
    );
    assert!(harness.with(|mapper| mapper.translate(first)).is_none());
    assert_eq!(
        harness.with(|mapper| mapper.translate(live)).unwrap().0,
        phys(80)
    );
    assert_eq!(harness.tlb.ranges.as_slice(), &[(first.data(), FRAME)]);
}

#[test]
fn fresh_range_falls_back_to_per_page_without_a_range_backend() {
    let mut harness = Harness::new(128);
    let mut tlb = PageTlb::default();
    let address = virt(0x0000_0000_7000_0000);
    let leaves = harness.with_page_tlb(&mut tlb, |mapper| {
        mapper
            .map_fresh_range(address, phys(16), 2 * FRAME, PageFlags::kernel_rw())
            .expect("fresh range")
    });
    assert_eq!(leaves, 2);
    assert_eq!(tlb.pages, [address.data(), address.data() + FRAME]);
}

#[test]
fn live_unmap_and_protect_keep_the_per_page_invalidation() {
    let mut harness = Harness::new(128);
    let address = virt(0x0000_0000_5000_0000);
    harness.with(|mapper| {
        mapper
            .map(address, phys(20), PageFlags::kernel_rw(), PageSize::Size4K)
            .expect("map")
    });
    harness.tlb.pages.clear();
    harness.with(|mapper| {
        mapper
            .protect(address, PageFlags::kernel_ro())
            .expect("protect")
    });
    assert_eq!(harness.tlb.pages.as_slice(), &[address.data()]);
    harness.tlb.pages.clear();
    assert_eq!(
        harness.with(|mapper| mapper.unmap(address).expect("unmap")),
        phys(20)
    );
    assert_eq!(harness.tlb.pages.as_slice(), &[address.data()]);
    assert!(harness.tlb.ranges.is_empty());
}

#[test]
fn supervisor_leaf_with_user_tables_is_published_once() {
    let mut harness = Harness::new(128);
    let address = virt(0x0000_0000_5000_0000);
    let flags = PageFlags::from_bits(crate::page::PRESENT | crate::page::NO_EXECUTE);
    harness
        .with(|mapper| mapper.map_with_user_tables(address, phys(20), flags, PageSize::Size4K))
        .expect("direct supervisor-only mapping");

    assert_eq!(harness.tlb.pages.as_slice(), &[address.data()]);
    assert!(harness.tlb.ranges.is_empty());
    let (physical, leaf_flags, _) = harness
        .with(|mapper| mapper.translate(address))
        .expect("published leaf");
    assert_eq!(physical, phys(20));
    assert!(leaf_flags.is_present());
    assert!(!leaf_flags.is_user());

    // x86-64 derives ancestor U/S bits from the first leaf. Check every published ancestor
    // explicitly: a supervisor-only leaf must not make a later user PROTECT unreachable.
    let mut table = PageTable::new(harness.root, 3);
    for level in (0..4).rev() {
        let entry = table
            .entry_acquire(&harness.phys, table.index_of(address))
            .expect("table entry");
        if level == 0 {
            assert_eq!(entry.raw() & crate::page::USER, 0);
        } else {
            assert_ne!(entry.raw() & crate::page::USER, 0, "level {level}");
            table = PageTable::new(entry.address(), level - 1);
        }
    }
}

#[test]
fn unmap_range_removes_every_leaf_and_publishes_once() {
    let mut harness = Harness::new(128);
    let address = virt(0x0000_0000_6800_0000);
    let frames = [phys(16), phys(20), phys(24)];
    harness.with(|mapper| {
        mapper
            .map_fresh_pages(address, &frames, PageFlags::kernel_rw())
            .expect("fresh pages")
    });
    harness.tlb.pages.clear();
    harness.tlb.ranges.clear();
    let before = mapping_stats();
    let removed = harness.with(|mapper| mapper.unmap_range(address, 3 * FRAME).expect("range"));
    let after = mapping_stats();

    assert_eq!(removed.leaves, 3);
    assert_eq!(
        removed.publications,
        Publications {
            pages: 0,
            ranges: 1
        }
    );
    assert!(harness.tlb.pages.is_empty(), "no per-leaf invalidation");
    assert_eq!(
        harness.tlb.ranges.as_slice(),
        &[(address.data(), 3 * FRAME)]
    );
    for page in 0..3 {
        let unmapped = virt(address.data() + page * FRAME);
        assert!(harness.with(|mapper| mapper.translate(unmapped)).is_none());
    }
    assert_eq!(after.removed_leaves - before.removed_leaves, 3);
    assert_eq!(after.range_invalidations - before.range_invalidations, 1);
    assert_eq!(after.page_invalidations - before.page_invalidations, 0);
}

#[test]
fn unmap_range_publishes_the_removed_prefix_on_a_hole() {
    let mut harness = Harness::new(128);
    let address = virt(0x0000_0000_6900_0000);
    harness.with(|mapper| {
        mapper
            .map_fresh_pages(
                address,
                &[phys(16), phys(20), phys(24)],
                PageFlags::kernel_rw(),
            )
            .expect("sparse pages")
    });
    // Remove the middle leaf so the range has a hole.
    harness.with(|mapper| {
        mapper
            .unmap(virt(address.data() + FRAME))
            .expect("middle leaf")
    });
    harness.tlb.pages.clear();
    harness.tlb.ranges.clear();

    let result = harness.with(|mapper| mapper.unmap_range(address, 3 * FRAME));
    assert_eq!(result, Err(MapError::NotMapped));
    assert_eq!(harness.tlb.ranges.as_slice(), &[(address.data(), FRAME)]);
    assert!(harness.with(|mapper| mapper.translate(address)).is_none());
    assert!(
        harness
            .with(|mapper| mapper.translate(virt(address.data() + 2 * FRAME)))
            .is_some()
    );
}

#[test]
fn unmap_range_rejects_a_misaligned_start() {
    let mut harness = Harness::new(8);
    let address = virt(0x0000_0000_5800_0001);
    assert_eq!(
        harness.with(|mapper| mapper.unmap_range(address, FRAME)),
        Err(MapError::Misaligned)
    );
}

#[test]
fn unmap_range_falls_back_to_per_page_without_a_range_backend() {
    let mut harness = Harness::new(128);
    let mut tlb = PageTlb::default();
    let address = virt(0x0000_0000_7000_0000);
    harness.with_page_tlb(&mut tlb, |mapper| {
        mapper
            .map_fresh_pages(address, &[phys(16), phys(20)], PageFlags::kernel_rw())
            .expect("fresh pages")
    });
    tlb.pages.clear();
    let removed = harness.with_page_tlb(&mut tlb, |mapper| {
        mapper.unmap_range(address, 2 * FRAME).expect("range")
    });
    assert_eq!(removed.leaves, 2);
    assert_eq!(tlb.pages, [address.data(), address.data() + FRAME]);
}
