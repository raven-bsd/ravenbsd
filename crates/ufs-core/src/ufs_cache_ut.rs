// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::IoError;
use crate::mkfs::{MkfsOptions, format};

struct Disk(Vec<u8>);
impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        buf.copy_from_slice(&self.0[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        self.0[offset as usize..offset as usize + buf.len()].copy_from_slice(buf);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

#[test]
fn cache_budget_is_lazy_bounded_and_survives_rollback() {
    let size = 8 * 1024 * 1024;
    let opts = MkfsOptions {
        size: size as u64,
        version: 2,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "cache",
        timestamp: 0,
    };
    let disk = format(Disk(vec![0; size]), &opts)
        .unwrap()
        .unmount()
        .unwrap();
    let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
    assert_eq!(ufs.set_block_cache_budget(0), Err(UfsError::Invalid));
    assert_eq!(
        ufs.set_block_cache_budget(31 * 4096),
        Err(UfsError::Invalid)
    );
    ufs.set_block_cache_budget(64 * 4096 + 1).unwrap();
    assert!(
        ufs.blocks.entries.is_empty(),
        "budget eagerly allocated data"
    );
    for frag in 1..=100 {
        ufs.block_data(frag).unwrap();
        assert!(ufs.blocks.entries.len() <= 64);
    }
    assert_eq!(
        ufs.blocks
            .entries
            .iter()
            .map(|b| b.data.len())
            .sum::<usize>(),
        64 * 4096
    );
    ufs.set_block_cache_budget(32 * 4096).unwrap();
    assert_eq!(ufs.blocks.entries.len(), 32);
    assert_eq!(ufs.blocks.entries[0].frag, 69);
    ufs.set_block_cache_budget(64 * 4096).unwrap();
    ufs.rollback_transaction().unwrap();
    assert_eq!(ufs.blocks.capacity, 64);
    assert!(ufs.blocks.entries.is_empty());
}
