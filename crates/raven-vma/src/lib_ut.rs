// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the VMA tree, including the per-mapping protection ceiling.

use super::*;
use alloc::vec;

const LOW: u64 = 0x1000;
const HIGH: u64 = 0x1000_0000;

fn tree() -> Vmas {
    Vmas::new(LOW..HIGH)
}

fn insert(tree: &mut Vmas, page: u64, pages: u64, prot: u8) {
    tree.insert(
        LOW + page * PAGE_SIZE,
        pages * PAGE_SIZE,
        prot,
        Backing::Anonymous,
    )
    .unwrap();
}

#[test]
fn insert_and_find_one_area() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0b011);
    let vma = tree.find(LOW + PAGE_SIZE).unwrap();
    assert_eq!(vma.start(), LOW + PAGE_SIZE);
    assert_eq!(vma.end(), LOW + 3 * PAGE_SIZE);
    assert_eq!(vma.prot(), 0b011);
    assert_eq!(vma.backing(), Backing::Anonymous);
    assert!(tree.find(LOW).is_none());
}

#[test]
fn entries_are_sorted_by_address() {
    let mut tree = tree();
    insert(&mut tree, 5, 1, 0);
    insert(&mut tree, 1, 1, 0);
    insert(&mut tree, 3, 1, 0);
    let starts: vec::Vec<u64> = tree.iter().map(|vma| vma.start()).collect();
    assert_eq!(
        starts,
        vec![LOW + PAGE_SIZE, LOW + 3 * PAGE_SIZE, LOW + 5 * PAGE_SIZE]
    );
}

#[test]
fn overlapping_insert_is_rejected_in_all_shapes() {
    let mut tree = tree();
    insert(&mut tree, 4, 4, 0);
    for (page, pages) in [(3, 2), (7, 2), (5, 1), (3, 10), (4, 4)] {
        let start = LOW + page * PAGE_SIZE;
        assert_eq!(
            tree.insert(start, pages * PAGE_SIZE, 0, Backing::Anonymous),
            Err(VmaError::Overlap),
            "page {page} len {pages}"
        );
    }
}

#[test]
fn adjacent_inserts_are_allowed() {
    let mut tree = tree();
    insert(&mut tree, 1, 1, 0);
    insert(&mut tree, 2, 1, 0);
    assert_eq!(tree.len(), 2);
}

#[test]
fn writable_and_executable_is_rejected() {
    let mut tree = tree();
    assert_eq!(
        tree.insert(LOW, PAGE_SIZE, 0b110, Backing::Anonymous),
        Err(VmaError::WriteExecute)
    );
}

#[test]
fn unknown_protection_bits_are_rejected() {
    let mut tree = tree();
    assert_eq!(
        tree.insert(LOW, PAGE_SIZE, 0b1000, Backing::Anonymous),
        Err(VmaError::InvalidProtection)
    );
}

#[test]
fn misaligned_and_zero_length_are_rejected() {
    let mut tree = tree();
    assert_eq!(
        tree.insert(LOW + 1, PAGE_SIZE, 0, Backing::Anonymous),
        Err(VmaError::Misaligned)
    );
    assert_eq!(
        tree.insert(LOW, PAGE_SIZE + 1, 0, Backing::Anonymous),
        Err(VmaError::Misaligned)
    );
    assert_eq!(
        tree.insert(LOW, 0, 0, Backing::Anonymous),
        Err(VmaError::ZeroLength)
    );
}

#[test]
fn out_of_range_are_rejected() {
    let mut tree = tree();
    assert_eq!(
        tree.insert(LOW - PAGE_SIZE, PAGE_SIZE, 0, Backing::Anonymous),
        Err(VmaError::OutOfRange)
    );
    assert_eq!(
        tree.insert(HIGH, PAGE_SIZE, 0, Backing::Anonymous),
        Err(VmaError::OutOfRange)
    );
    assert_eq!(
        tree.insert(HIGH - PAGE_SIZE, 2 * PAGE_SIZE, 0, Backing::Anonymous),
        Err(VmaError::OutOfRange)
    );
}

#[test]
fn end_overflow_is_rejected() {
    let mut tree = tree();
    assert_eq!(
        tree.insert(u64::MAX - PAGE_SIZE + 1, PAGE_SIZE, 0, Backing::Anonymous),
        Err(VmaError::OutOfRange)
    );
}

#[test]
fn remove_entire_area() {
    let mut tree = tree();
    insert(&mut tree, 1, 4, 0);
    tree.remove(LOW + PAGE_SIZE, 4 * PAGE_SIZE).unwrap();
    assert!(tree.is_empty());
}

#[test]
fn remove_left_part() {
    let mut tree = tree();
    insert(&mut tree, 1, 4, 0);
    tree.remove(LOW + PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
    assert_eq!(tree.len(), 1);
    assert_eq!(
        tree.find(LOW + 3 * PAGE_SIZE).unwrap().start(),
        LOW + 3 * PAGE_SIZE
    );
}

#[test]
fn remove_right_part() {
    let mut tree = tree();
    insert(&mut tree, 1, 4, 0);
    tree.remove(LOW + 3 * PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
    let vma = tree.find(LOW + PAGE_SIZE).unwrap();
    assert_eq!(vma.end(), LOW + 3 * PAGE_SIZE);
}

#[test]
fn remove_middle_splits_area() {
    let mut tree = tree();
    insert(&mut tree, 1, 6, 0);
    tree.remove(LOW + 3 * PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
    assert_eq!(tree.len(), 2);
    assert_eq!(
        tree.find(LOW + PAGE_SIZE).unwrap().end(),
        LOW + 3 * PAGE_SIZE
    );
    assert_eq!(
        tree.find(LOW + 5 * PAGE_SIZE).unwrap().start(),
        LOW + 5 * PAGE_SIZE
    );
    assert!(tree.find(LOW + 3 * PAGE_SIZE).is_none());
}

#[test]
fn remove_splits_initfs_offset() {
    let mut tree = tree();
    let start = LOW + PAGE_SIZE;
    tree.insert(
        start,
        6 * PAGE_SIZE,
        0,
        Backing::Initfs { offset: 0x10_0000 },
    )
    .unwrap();
    tree.remove(LOW + 3 * PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
    let right = tree.find(LOW + 5 * PAGE_SIZE).unwrap();
    assert_eq!(
        right.backing(),
        Backing::Initfs {
            offset: 0x10_0000 + 4 * PAGE_SIZE
        }
    );
    let left = tree.find(LOW + PAGE_SIZE).unwrap();
    assert_eq!(left.backing(), Backing::Initfs { offset: 0x10_0000 });
}

#[test]
fn remove_no_overlap_is_noop() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0);
    tree.remove(LOW + 10 * PAGE_SIZE, PAGE_SIZE).unwrap();
    assert_eq!(tree.len(), 1);
}

#[test]
fn remove_across_two_areas() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0);
    insert(&mut tree, 3, 2, 0);
    tree.remove(LOW + 2 * PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
    assert_eq!(tree.len(), 2);
    assert_eq!(
        tree.find(LOW + PAGE_SIZE).unwrap().end(),
        LOW + 2 * PAGE_SIZE
    );
    assert_eq!(
        tree.find(LOW + 4 * PAGE_SIZE).unwrap().start(),
        LOW + 4 * PAGE_SIZE
    );
}

#[test]
fn remove_one_area_reuses_the_entries_buffer() {
    let mut tree = tree();
    for page in (1..32).step_by(2) {
        insert(&mut tree, page, 1, 0);
    }
    let before: vec::Vec<Vma> = tree.iter().copied().collect();
    let capacity = tree.entries.capacity();
    let buffer = tree.entries.as_ptr();
    let target = LOW + 9 * PAGE_SIZE;
    tree.remove(target, PAGE_SIZE).unwrap();
    assert_eq!(
        tree.entries.capacity(),
        capacity,
        "a one-page unmap rebuilt the VMA table"
    );
    assert_eq!(
        tree.entries.as_ptr(),
        buffer,
        "a one-page unmap moved the VMA buffer"
    );
    let expected: vec::Vec<Vma> = before
        .into_iter()
        .filter(|vma| vma.start() != target)
        .collect();
    assert_eq!(tree.iter().copied().collect::<vec::Vec<Vma>>(), expected);
}

#[test]
fn remove_reports_the_touched_entries() {
    let mut tree = tree();
    insert(&mut tree, 1, 1, 0);
    insert(&mut tree, 2, 4, 0);
    insert(&mut tree, 6, 1, 0);
    assert_eq!(tree.remove(LOW + 2 * PAGE_SIZE, PAGE_SIZE), Ok(1));
    assert_eq!(tree.remove(LOW + 6 * PAGE_SIZE, PAGE_SIZE), Ok(1));
    assert_eq!(tree.remove(LOW + 10 * PAGE_SIZE, PAGE_SIZE), Ok(0));
    assert_eq!(tree.len(), 2);
}

#[test]
fn find_free_examines_fragmented_entries_once() {
    let mut tree = tree();
    let pages = 64u64;
    let mut page = 1u64;
    while page <= pages {
        insert(&mut tree, page, 1, 0);
        page += 1;
    }
    let (address, examined) = tree
        .find_free_examined(PAGE_SIZE, LOW + PAGE_SIZE, PAGE_SIZE)
        .unwrap();
    assert_eq!(address, LOW + (pages + 1) * PAGE_SIZE);
    assert!(
        examined <= tree.len() + 1,
        "examined {examined} entries for {} fragmented areas",
        tree.len()
    );
}

#[test]
fn find_free_examines_a_hole_with_one_forward_pass() {
    let mut tree = tree();
    insert(&mut tree, 1, 3, 0);
    insert(&mut tree, 6, 2, 0);
    let (address, examined) = tree
        .find_free_examined(PAGE_SIZE, LOW + PAGE_SIZE, PAGE_SIZE)
        .unwrap();
    assert_eq!(address, LOW + 4 * PAGE_SIZE);
    assert!(
        examined <= tree.len() + 1,
        "examined {examined} entries for {} areas",
        tree.len()
    );
}

#[test]
fn protect_middle_splits_and_changes_only_middle() {
    let mut tree = tree();
    insert(&mut tree, 1, 6, 0b001);
    tree.protect(LOW + 3 * PAGE_SIZE, 2 * PAGE_SIZE, 0b011)
        .unwrap();
    assert_eq!(tree.len(), 3);
    assert_eq!(tree.find(LOW + PAGE_SIZE).unwrap().prot(), 0b001);
    assert_eq!(tree.find(LOW + 3 * PAGE_SIZE).unwrap().prot(), 0b011);
    assert_eq!(tree.find(LOW + 5 * PAGE_SIZE).unwrap().prot(), 0b001);
}

#[test]
fn protect_left_and_right_parts() {
    let mut tree = tree();
    insert(&mut tree, 1, 4, 0);
    tree.protect(LOW + PAGE_SIZE, PAGE_SIZE, 0b001).unwrap();
    tree.protect(LOW + 4 * PAGE_SIZE, PAGE_SIZE, 0b001).unwrap();
    assert_eq!(tree.find(LOW + 2 * PAGE_SIZE).unwrap().prot(), 0);
    assert_eq!(tree.find(LOW + 4 * PAGE_SIZE).unwrap().prot(), 0b001);
}

#[test]
fn protect_splits_initfs_offset() {
    let mut tree = tree();
    tree.insert(
        LOW + PAGE_SIZE,
        6 * PAGE_SIZE,
        0,
        Backing::Initfs { offset: 0x20_0000 },
    )
    .unwrap();
    tree.protect(LOW + 3 * PAGE_SIZE, 2 * PAGE_SIZE, 0b011)
        .unwrap();
    assert_eq!(
        tree.find(LOW + 3 * PAGE_SIZE).unwrap().backing(),
        Backing::Initfs {
            offset: 0x20_0000 + 2 * PAGE_SIZE
        }
    );
    assert_eq!(
        tree.find(LOW + 5 * PAGE_SIZE).unwrap().backing(),
        Backing::Initfs {
            offset: 0x20_0000 + 4 * PAGE_SIZE
        }
    );
}

#[test]
fn find_examines_logarithmic_entries() {
    let mut tree = tree();
    let mut page = 1u64;
    while page <= 2047 {
        insert(&mut tree, page, 1, 0b011);
        page += 2;
    }
    let (found, examined) = tree.find_examined(LOW + 2047 * PAGE_SIZE);
    assert_eq!(found.unwrap().start(), LOW + 2047 * PAGE_SIZE);
    assert!(
        examined <= 12,
        "examined {examined} entries for {} sparse areas",
        tree.len()
    );
    let (missing, examined) = tree.find_examined(LOW + 2048 * PAGE_SIZE);
    assert!(missing.is_none());
    assert!(
        examined <= 12,
        "examined {examined} entries for a miss in {} sparse areas",
        tree.len()
    );
}

#[test]
fn protect_one_page_reuses_the_entries_buffer() {
    let mut tree = tree();
    let mut page = 1u64;
    while page <= 255 {
        insert(&mut tree, page, 1, 0b011);
        page += 2;
    }
    let capacity = tree.entries.capacity();
    let buffer = tree.entries.as_ptr();
    let target = LOW + 129 * PAGE_SIZE;
    let stats = tree
        .protect(target, PAGE_SIZE, 0b001)
        .expect("protect a mapped page");
    assert_eq!(
        stats.examined, 1,
        "a one-page protect examined the whole sparse table"
    );
    assert!(
        stats.planned <= 1,
        "a one-page protect planned {} entries",
        stats.planned
    );
    assert!(
        stats.reserved <= 3,
        "a one-page protect reserved {} entries",
        stats.reserved
    );
    assert_eq!(
        tree.entries.capacity(),
        capacity,
        "a one-page protect rebuilt the VMA table"
    );
    assert_eq!(
        tree.entries.as_ptr(),
        buffer,
        "a one-page protect moved the VMA buffer"
    );
    assert_eq!(tree.find(target).expect("target survives").prot(), 0b001);
    assert_eq!(
        tree.find(target - 2 * PAGE_SIZE)
            .expect("neighbour survives")
            .prot(),
        0b011
    );
}

#[test]
fn protect_sparse_range_plans_only_the_intersecting_entries() {
    let mut tree = tree();
    insert(&mut tree, 1, 1, 0b011);
    insert(&mut tree, 2, 1, 0b011);
    insert(&mut tree, 3, 1, 0b011);
    insert(&mut tree, 4, 1, 0b011);
    let mut page = 10u64;
    while page <= 300 {
        insert(&mut tree, page, 1, 0b011);
        page += 2;
    }
    let buffer = tree.entries.as_ptr();
    let stats = tree
        .protect(LOW + 2 * PAGE_SIZE, 2 * PAGE_SIZE, 0b001)
        .expect("protect a sparse two-entry range");
    assert_eq!(
        stats.examined, 2,
        "a two-entry protect examined unrelated areas"
    );
    assert_eq!(
        stats.planned, 2,
        "a two-entry protect planned extra entries"
    );
    assert_eq!(
        tree.entries.as_ptr(),
        buffer,
        "a two-entry protect moved the VMA buffer"
    );
    assert_eq!(tree.find(LOW + PAGE_SIZE).unwrap().prot(), 0b011);
    assert_eq!(tree.find(LOW + 2 * PAGE_SIZE).unwrap().prot(), 0b001);
    assert_eq!(tree.find(LOW + 3 * PAGE_SIZE).unwrap().prot(), 0b001);
    assert_eq!(tree.find(LOW + 4 * PAGE_SIZE).unwrap().prot(), 0b011);
    assert_eq!(tree.find(LOW + 10 * PAGE_SIZE).unwrap().prot(), 0b011);
}

#[test]
fn protect_boundary_split_plans_one_entry_and_three_pieces() {
    let mut tree = tree();
    insert(&mut tree, 100, 8, 0b011);
    let mut page = 1u64;
    while page <= 63 {
        insert(&mut tree, page, 1, 0b011);
        page += 2;
    }
    let before = tree.len();
    let stats = tree
        .protect(LOW + 102 * PAGE_SIZE, 2 * PAGE_SIZE, 0b001)
        .expect("protect the middle of one area");
    assert_eq!(stats.examined, 1, "a split examined unrelated areas");
    assert_eq!(
        stats.planned, 3,
        "a split must plan the two boundary pieces"
    );
    assert_eq!(tree.len(), before.saturating_add(2));
    assert_eq!(tree.find(LOW + 101 * PAGE_SIZE).unwrap().prot(), 0b011);
    assert_eq!(tree.find(LOW + 102 * PAGE_SIZE).unwrap().prot(), 0b001);
    assert_eq!(tree.find(LOW + 104 * PAGE_SIZE).unwrap().prot(), 0b011);
}

#[test]
fn protect_no_overlap_does_no_vma_work() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0b011);
    let stats = tree
        .protect(LOW + 10 * PAGE_SIZE, PAGE_SIZE, 0b001)
        .expect("an unmapped protect is a no-op");
    assert_eq!(stats, ProtectStats::default());
}

#[test]
fn protect_writable_execute_is_rejected() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0);
    assert_eq!(
        tree.protect(LOW + PAGE_SIZE, PAGE_SIZE, 0b110),
        Err(VmaError::WriteExecute)
    );
}

#[test]
fn protect_with_no_overlap_is_noop() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0);
    tree.protect(LOW + 10 * PAGE_SIZE, PAGE_SIZE, 0b011)
        .unwrap();
    assert_eq!(tree.find(LOW + PAGE_SIZE).unwrap().prot(), 0);
}

#[test]
fn find_free_in_empty_tree_uses_range_start() {
    let tree = tree();
    assert_eq!(tree.find_free(PAGE_SIZE, 0, PAGE_SIZE), Some(LOW));
}

#[test]
fn find_free_above_hint() {
    let tree = tree();
    assert_eq!(
        tree.find_free(PAGE_SIZE, LOW + 8 * PAGE_SIZE, PAGE_SIZE),
        Some(LOW + 8 * PAGE_SIZE)
    );
}

#[test]
fn find_free_skips_existing_area() {
    let mut tree = tree();
    insert(&mut tree, 1, 3, 0);
    assert_eq!(tree.find_free(PAGE_SIZE, 0, PAGE_SIZE), Some(LOW));
    assert_eq!(
        tree.find_free(PAGE_SIZE, LOW + 4 * PAGE_SIZE, PAGE_SIZE),
        Some(LOW + 4 * PAGE_SIZE)
    );
}

#[test]
fn find_free_uses_gap_after_hint() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0);
    insert(&mut tree, 5, 2, 0);
    assert_eq!(
        tree.find_free(2 * PAGE_SIZE, LOW + PAGE_SIZE, PAGE_SIZE),
        Some(LOW + 3 * PAGE_SIZE)
    );
}

#[test]
fn find_free_respects_alignment() {
    let tree = tree();
    assert_eq!(
        tree.find_free(PAGE_SIZE, LOW + PAGE_SIZE, 2 * 0x20_0000),
        Some(0x40_0000)
    );
}

#[test]
fn find_free_returns_none_when_no_space() {
    let mut tree = Vmas::new(LOW..LOW + 4 * PAGE_SIZE);
    insert(&mut tree, 0, 4, 0);
    assert_eq!(tree.find_free(PAGE_SIZE, 0, PAGE_SIZE), None);
}

#[test]
fn find_free_rejects_invalid_length_or_alignment() {
    let tree = tree();
    assert_eq!(tree.find_free(0, 0, PAGE_SIZE), None);
    assert_eq!(tree.find_free(PAGE_SIZE + 1, 0, PAGE_SIZE), None);
    assert_eq!(tree.find_free(PAGE_SIZE, 0, 3), None);
}

#[test]
fn is_free_and_fully_mapped_detect_holes() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0);
    insert(&mut tree, 4, 2, 0);
    assert!(tree.is_free(LOW + 3 * PAGE_SIZE, PAGE_SIZE));
    assert!(!tree.is_free(LOW + 2 * PAGE_SIZE, 2 * PAGE_SIZE));
    assert!(tree.is_fully_mapped(LOW + PAGE_SIZE, 2 * PAGE_SIZE));
    assert!(!tree.is_fully_mapped(LOW + PAGE_SIZE, 4 * PAGE_SIZE));
    assert!(!tree.is_fully_mapped(LOW, PAGE_SIZE));
    assert!(!tree.is_fully_mapped(LOW, 0));
}

#[test]
fn iterator_and_len_track_entries() {
    let mut tree = tree();
    assert!(tree.is_empty());
    insert(&mut tree, 1, 1, 0);
    insert(&mut tree, 3, 1, 0);
    assert_eq!(tree.len(), 2);
    let len: usize = tree.iter().count();
    assert_eq!(len, 2);
}

#[test]
fn vma_contains_boundaries() {
    let mut tree = tree();
    insert(&mut tree, 1, 2, 0);
    let vma = tree.find(LOW + PAGE_SIZE).unwrap();
    assert!(vma.contains(LOW + PAGE_SIZE));
    assert!(vma.contains(LOW + 2 * PAGE_SIZE));
    assert!(!vma.contains(LOW + 3 * PAGE_SIZE));
    assert!(!vma.contains(LOW));
}

#[test]
fn range_is_exposed() {
    let tree = tree();
    assert_eq!(tree.range(), LOW..HIGH);
}

#[test]
fn restricted_object_cannot_gain_exec_through_protect() {
    let mut tree = tree();
    tree.insert_with_max(
        LOW + PAGE_SIZE,
        2 * PAGE_SIZE,
        0b001,
        0b001,
        Backing::Anonymous,
    )
    .unwrap();
    let before: vec::Vec<Vma> = tree.iter().copied().collect();
    assert_eq!(
        tree.protect(LOW + PAGE_SIZE, 2 * PAGE_SIZE, 0b101),
        Err(VmaError::AuthorityExceeded)
    );
    let after: vec::Vec<Vma> = tree.iter().copied().collect();
    assert_eq!(after, before);
    let vma = tree.find(LOW + PAGE_SIZE).unwrap();
    assert_eq!(vma.prot(), 0b001);
    assert_eq!(vma.max_prot(), 0b001);
}

#[test]
fn writable_restricted_object_cannot_gain_exec_through_protect() {
    let mut tree = tree();
    // A writable mapping of a capability without EXEC has a read-write ceiling. The writable
    // bit is not an execution grant; only Rights::EXEC (or an anonymous mapping) is.
    tree.insert_with_max(
        LOW + PAGE_SIZE,
        2 * PAGE_SIZE,
        0b011,
        0b011,
        Backing::Anonymous,
    )
    .unwrap();
    let before: vec::Vec<Vma> = tree.iter().copied().collect();
    assert_eq!(
        tree.protect(LOW + PAGE_SIZE, 2 * PAGE_SIZE, 0b101),
        Err(VmaError::AuthorityExceeded)
    );
    assert_eq!(tree.iter().copied().collect::<vec::Vec<Vma>>(), before);
    assert_eq!(
        tree.protect(LOW + 2 * PAGE_SIZE, PAGE_SIZE, 0b101),
        Err(VmaError::AuthorityExceeded)
    );
    assert_eq!(tree.iter().copied().collect::<vec::Vec<Vma>>(), before);
    assert_eq!(tree.find(LOW + PAGE_SIZE).unwrap().prot(), 0b011);
    assert_eq!(tree.find(LOW + PAGE_SIZE).unwrap().max_prot(), 0b011);
}

#[test]
fn authorized_object_keeps_legitimate_transitions() {
    let mut tree = tree();
    tree.insert_with_max(
        LOW + PAGE_SIZE,
        2 * PAGE_SIZE,
        0b001,
        0b101,
        Backing::Anonymous,
    )
    .unwrap();
    tree.protect(LOW + PAGE_SIZE, 2 * PAGE_SIZE, 0b101).unwrap();
    assert_eq!(tree.find(LOW + PAGE_SIZE).unwrap().prot(), 0b101);
    assert_eq!(tree.find(LOW + 2 * PAGE_SIZE).unwrap().prot(), 0b101);
    assert_eq!(tree.find(LOW + PAGE_SIZE).unwrap().max_prot(), 0b101);
    // W^X still rejects write plus execute.
    assert_eq!(
        tree.protect(LOW + PAGE_SIZE, 2 * PAGE_SIZE, 0b110),
        Err(VmaError::WriteExecute)
    );
}

#[test]
fn ceiling_survives_split_and_partial_ranges() {
    let mut tree = tree();
    // Two adjacent VMAs: an anonymous writable mapping (full ceiling) and a read-only one.
    tree.insert_with_max(
        LOW + PAGE_SIZE,
        2 * PAGE_SIZE,
        0b011,
        0b111,
        Backing::Anonymous,
    )
    .unwrap();
    tree.insert_with_max(
        LOW + 3 * PAGE_SIZE,
        2 * PAGE_SIZE,
        0b001,
        0b001,
        Backing::Anonymous,
    )
    .unwrap();
    let before: vec::Vec<Vma> = tree.iter().copied().collect();
    // The range spans both VMAs; the restricted page must reject the whole change.
    assert_eq!(
        tree.protect(LOW + 2 * PAGE_SIZE, 2 * PAGE_SIZE, 0b101),
        Err(VmaError::AuthorityExceeded)
    );
    assert_eq!(tree.iter().copied().collect::<vec::Vec<Vma>>(), before);
    // The writable VMA narrows to RX and keeps its ceiling through the split.
    tree.protect(LOW + PAGE_SIZE, 2 * PAGE_SIZE, 0b101).unwrap();
    let writable = tree.find(LOW + PAGE_SIZE).unwrap();
    assert_eq!(writable.prot(), 0b101);
    assert_eq!(writable.max_prot(), 0b111);
    // A no-op change still succeeds.
    tree.protect(LOW + 3 * PAGE_SIZE, 2 * PAGE_SIZE, 0b001)
        .unwrap();
    // Removing the middle of the writable mapping keeps the ceiling on both parts.
    tree.protect(LOW + PAGE_SIZE, PAGE_SIZE, 0b011).unwrap();
    tree.remove(LOW + 2 * PAGE_SIZE, PAGE_SIZE).unwrap();
    assert_eq!(tree.find(LOW + PAGE_SIZE).unwrap().max_prot(), 0b111);
    assert_eq!(tree.find(LOW + 3 * PAGE_SIZE).unwrap().max_prot(), 0b001);
}

#[test]
fn insert_rejects_protection_above_ceiling() {
    let mut tree = tree();
    assert_eq!(
        tree.insert_with_max(LOW + PAGE_SIZE, PAGE_SIZE, 0b101, 0b001, Backing::Anonymous),
        Err(VmaError::AuthorityExceeded)
    );
    assert!(tree.is_empty());
}

#[test]
fn random_operations_against_page_bitmap_model() {
    let base = 0x10_0000u64;
    let pages = 64u64;
    let mut tree = Vmas::new(base..base + pages * PAGE_SIZE);
    let mut model: vec::Vec<Option<(u8, Backing)>> = vec![None; pages as usize];
    let mut state = 0x1234_5678u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    for _ in 0..3000 {
        let value = next();
        let op = value % 3;
        let start_page = u64::from(next() % pages as u32);
        let max_len = (pages - start_page).max(1);
        let length = 1 + u64::from(next() % max_len.min(4) as u32);
        let start = base + start_page * PAGE_SIZE;
        let len = length * PAGE_SIZE;
        let prot = [0u8, 0b001, 0b010, 0b100, 0b011, 0b101][(next() % 6) as usize];
        let backing = if next() & 1 == 0 {
            Backing::Anonymous
        } else {
            Backing::Initfs {
                offset: u64::from(next() % 0x10_0000),
            }
        };
        let backing = match backing {
            Backing::Initfs { offset } => Backing::Initfs {
                offset: offset & !(PAGE_SIZE - 1),
            },
            Backing::Anonymous => Backing::Anonymous,
        };
        match op {
            0 => {
                let overlaps = (0..length).any(|i| {
                    model
                        .get((start_page + i) as usize)
                        .is_some_and(Option::is_some)
                });
                let result = tree.insert(start, len, prot, backing);
                if overlaps || prot & 0b110 == 0b110 {
                    assert!(result.is_err(), "insert should fail");
                } else {
                    assert_eq!(result, Ok(()));
                    for i in 0..length {
                        let page_backing = match backing {
                            Backing::Anonymous => Backing::Anonymous,
                            Backing::Initfs { offset } => Backing::Initfs {
                                offset: offset + i * PAGE_SIZE,
                            },
                        };
                        if let Some(slot) = model.get_mut((start_page + i) as usize) {
                            *slot = Some((prot, page_backing));
                        }
                    }
                }
            }
            1 => {
                let result = tree.remove(start, len);
                result.unwrap();
                for i in 0..length {
                    if let Some(slot) = model.get_mut((start_page + i) as usize) {
                        *slot = None;
                    }
                }
            }
            _ => {
                let result = tree.protect(start, len, prot);
                if prot & 0b110 == 0b110 {
                    assert_eq!(result, Err(VmaError::WriteExecute));
                } else {
                    assert!(result.is_ok());
                    for i in 0..length {
                        if let Some(slot) = model.get_mut((start_page + i) as usize)
                            && let Some((_, backing)) = *slot
                        {
                            *slot = Some((prot, backing));
                        }
                    }
                }
            }
        }

        // Every mapped page must have the model protection and backing.
        for (index, expected) in model.iter().enumerate() {
            let address = base + index as u64 * PAGE_SIZE;
            match expected {
                Some((prot, backing)) => {
                    let vma = tree.find(address).expect("mapped page without VMA");
                    assert_eq!(vma.prot(), *prot);
                    let expected_backing = match backing {
                        Backing::Anonymous => Backing::Anonymous,
                        Backing::Initfs { offset } => Backing::Initfs {
                            offset: offset
                                .saturating_sub((address - vma.start()) & !(PAGE_SIZE - 1)),
                        },
                    };
                    assert_eq!(vma.backing(), expected_backing);
                }
                None => assert!(tree.find(address).is_none()),
            }
        }
    }
}
