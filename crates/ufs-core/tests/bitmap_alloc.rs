// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Public allocator regression for multiple filesystem blocks in one bitmap byte.

mod common;

use common::VecDisk;
use ufs_core::mkfs::{MkfsOptions, format};
use ufs_core::{MountOptions, Ufs};

fn check_subblock_allocation(fragments: u32) {
    for version in [1, 2] {
        let size = 16 * 1024 * 1024;
        let opts = MkfsOptions {
            size,
            version,
            block_size: 4096,
            fragment_size: 4096 / fragments,
            bytes_per_inode: 4096,
            minfree: 5,
            label: "bitmap-scan",
            timestamp: 1_767_225_600,
        };
        let mut ufs = format(VecDisk::new(vec![0; size as usize]), &opts).unwrap();
        let before = ufs.statfs().blocks_free;
        let mut allocated = Vec::new();
        let mut checked = false;
        // A fresh data area is contiguous. Find a byte-aligned allocated block,
        // then make its now-occupied address the next search preference. The
        // next free block is the following sub-block, not the next bitmap byte.
        for lbn in 0..8 {
            let first = ufs.alloc_block(ufs.root(), lbn, None, 4096).unwrap();
            allocated.push(first);
            if first.is_multiple_of(8) {
                let next = ufs
                    .alloc_block(ufs.root(), lbn + 1, Some(first), 4096)
                    .unwrap();
                allocated.push(next);
                assert_eq!(
                    next,
                    first + u64::from(fragments),
                    "UFS{version} fragments={fragments}: skipped a free bitmap sub-block"
                );
                checked = true;
                break;
            }
        }
        assert!(checked, "did not reach a byte-aligned free-data block");
        ufs.verify_allocation().unwrap();
        for addr in allocated {
            ufs.free_frags(addr, 4096).unwrap();
        }
        ufs.verify_allocation().unwrap();
        assert_eq!(ufs.statfs().blocks_free, before);
        let disk = ufs.unmount().unwrap();
        let mounted = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
        assert_eq!(mounted.statfs().blocks_free, before);
        assert!(mounted.is_clean());
    }
}

#[test]
fn allocation_scans_every_subblock_frag1() {
    check_subblock_allocation(1);
}

#[test]
fn allocation_scans_every_subblock_frag2() {
    check_subblock_allocation(2);
}

#[test]
fn allocation_scans_every_subblock_frag4() {
    check_subblock_allocation(4);
}

#[test]
fn allocation_frag8_remains_unchanged() {
    check_subblock_allocation(8);
}
