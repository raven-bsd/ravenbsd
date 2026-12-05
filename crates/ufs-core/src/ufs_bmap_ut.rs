// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the logical-to-physical mapper and the donor extent walk.

use super::*;
use crate::types::Timespec;
use alloc_crate::vec::Vec;
use std::collections::BTreeMap;

fn inode(db: [u64; 12], ib: [u64; 3]) -> Inode {
    Inode {
        raw: Vec::new(),
        mode: 0o100644,
        nlink: 1,
        uid: 0,
        gid: 0,
        size: 0,
        blocks: 0,
        atime: Timespec::default(),
        mtime: Timespec::default(),
        ctime: Timespec::default(),
        flags: 0,
        r#gen: 0,
        rdev: 0,
        db,
        ib,
    }
}

#[test]
fn plan_direct_blocks() {
    assert_eq!(plan(0, 4).expect("direct"), BmapPlan::Direct(0));
    assert_eq!(plan(11, 4).expect("direct"), BmapPlan::Direct(11));
}

#[test]
fn plan_single_indirect_bounds() {
    assert_eq!(
        plan(12, 4).expect("single"),
        BmapPlan::Indirect {
            level: 1,
            indices: [0, 0, 0]
        }
    );
    assert_eq!(
        plan(15, 4).expect("single"),
        BmapPlan::Indirect {
            level: 1,
            indices: [3, 0, 0]
        }
    );
}

#[test]
fn plan_double_indirect_bounds() {
    assert_eq!(
        plan(16, 4).expect("double"),
        BmapPlan::Indirect {
            level: 2,
            indices: [0, 0, 0]
        }
    );
    assert_eq!(
        plan(31, 4).expect("double"),
        BmapPlan::Indirect {
            level: 2,
            indices: [3, 3, 0]
        }
    );
}

#[test]
fn plan_triple_indirect_bounds() {
    assert_eq!(
        plan(32, 4).expect("triple"),
        BmapPlan::Indirect {
            level: 3,
            indices: [0, 0, 0]
        }
    );
    assert_eq!(
        plan(95, 4).expect("triple"),
        BmapPlan::Indirect {
            level: 3,
            indices: [3, 3, 3]
        }
    );
}

#[test]
fn plan_beyond_triple_is_invalid() {
    assert_eq!(plan(96, 4), Err(UfsError::Invalid));
}

#[test]
fn follow_direct_and_hole() {
    let mut db = [0u64; 12];
    db[0] = 42;
    let ip = inode(db, [0; 3]);
    let mut read = |_frag: u64, _idx: u32| Ok(0u64);
    assert_eq!(
        follow(&ip, BmapPlan::Direct(0), &mut read).expect("direct"),
        Some(42)
    );
    assert_eq!(
        follow(&ip, BmapPlan::Direct(1), &mut read).expect("hole"),
        None
    );
}

#[test]
fn follow_single_indirect() {
    let mut ib = [0u64; 3];
    ib[0] = 100;
    let ip = inode([0; 12], ib);
    let mut pointers = BTreeMap::new();
    pointers.insert((100u64, 0u32), 200u64);
    let mut read = |frag: u64, idx: u32| Ok(*pointers.get(&(frag, idx)).unwrap_or(&0));
    assert_eq!(
        follow(
            &ip,
            BmapPlan::Indirect {
                level: 1,
                indices: [0, 0, 0]
            },
            &mut read
        )
        .expect("single"),
        Some(200)
    );
}

#[test]
fn follow_double_indirect() {
    let mut ib = [0u64; 3];
    ib[1] = 100;
    let ip = inode([0; 12], ib);
    let mut pointers = BTreeMap::new();
    pointers.insert((100u64, 2u32), 200u64);
    pointers.insert((200u64, 1u32), 300u64);
    let mut read = |frag: u64, idx: u32| Ok(*pointers.get(&(frag, idx)).unwrap_or(&0));
    assert_eq!(
        follow(
            &ip,
            BmapPlan::Indirect {
                level: 2,
                indices: [2, 1, 0]
            },
            &mut read
        )
        .expect("double"),
        Some(300)
    );
}

#[test]
fn follow_triple_indirect() {
    let mut ib = [0u64; 3];
    ib[2] = 100;
    let ip = inode([0; 12], ib);
    let mut pointers = BTreeMap::new();
    pointers.insert((100u64, 0u32), 200u64);
    pointers.insert((200u64, 0u32), 300u64);
    pointers.insert((300u64, 7u32), 400u64);
    let mut read = |frag: u64, idx: u32| Ok(*pointers.get(&(frag, idx)).unwrap_or(&0));
    assert_eq!(
        follow(
            &ip,
            BmapPlan::Indirect {
                level: 3,
                indices: [0, 0, 7]
            },
            &mut read
        )
        .expect("triple"),
        Some(400)
    );
}

#[test]
fn follow_zero_root_is_hole() {
    let ip = inode([0; 12], [0; 3]);
    let mut read = |_frag: u64, _idx: u32| Ok(1u64);
    assert_eq!(
        follow(
            &ip,
            BmapPlan::Indirect {
                level: 2,
                indices: [0, 0, 0]
            },
            &mut read
        )
        .expect("hole"),
        None
    );
}

#[test]
fn follow_zero_pointer_is_hole() {
    let mut ib = [0u64; 3];
    ib[0] = 100;
    let ip = inode([0; 12], ib);
    let mut read = |_frag: u64, _idx: u32| Ok(0u64);
    assert_eq!(
        follow(
            &ip,
            BmapPlan::Indirect {
                level: 1,
                indices: [0, 0, 0]
            },
            &mut read
        )
        .expect("hole"),
        None
    );
}

#[test]
fn follow_propagates_pointer_errors() {
    let mut ib = [0u64; 3];
    ib[0] = 100;
    let ip = inode([0; 12], ib);
    let mut read = |_frag: u64, _idx: u32| Err(UfsError::Corrupt("test"));
    assert_eq!(
        follow(
            &ip,
            BmapPlan::Indirect {
                level: 1,
                indices: [0, 0, 0]
            },
            &mut read
        ),
        Err(UfsError::Corrupt("test"))
    );
}

#[test]
fn max_run_is_one_block_margin_below_maxphys() {
    assert_eq!(max_run(4096), 15, "64 KiB / 4 KiB - 1");
    assert_eq!(max_run(8192), 7, "64 KiB / 8 KiB - 1");
    assert_eq!(max_run(0), 0);
}

#[test]
fn sequential_requires_the_exact_step_and_a_mapped_previous_block() {
    assert!(is_sequential(100, 108, 8));
    assert!(!is_sequential(0, 8, 8), "a hole starts no extent");
    assert!(!is_sequential(100, 116, 8), "a gap is not sequential");
}

#[test]
fn run_after_counts_contiguous_blocks() {
    let mut blocks = BTreeMap::new();
    for lbn in 0..8u64 {
        blocks.insert(lbn, Some(100 + lbn * 8));
    }
    let run = run_after(0, Some(100), 31, 8, |lbn| {
        Ok(*blocks.get(&lbn).unwrap_or(&None))
    })
    .expect("run");
    assert_eq!(run, 7, "seven following blocks");
}

#[test]
fn run_after_stops_at_a_fragment_boundary() {
    let mut blocks = BTreeMap::new();
    blocks.insert(1u64, Some(108));
    blocks.insert(2u64, Some(200));
    let run = run_after(0, Some(100), 31, 8, |lbn| {
        Ok(*blocks.get(&lbn).unwrap_or(&None))
    })
    .expect("run");
    assert_eq!(run, 1, "the second block is not contiguous");
}

#[test]
fn run_after_stops_at_a_hole() {
    let run = run_after(0, Some(100), 31, 8, |_lbn| Ok(None)).expect("run");
    assert_eq!(run, 0, "a hole ends the extent");
}

#[test]
fn run_after_respects_maxrun() {
    let run = run_after(0, Some(100), 3, 8, |lbn| Ok(Some(100 + lbn * 8))).expect("run");
    assert_eq!(run, 3, "bounded by maxrun");
}

#[test]
fn run_after_of_a_hole_is_zero() {
    let run = run_after(0, None, 31, 8, |_lbn| Ok(Some(8))).expect("run");
    assert_eq!(run, 0);
}
