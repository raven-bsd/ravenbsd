// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::IoError;
use crate::mkfs::{MkfsOptions, format};

struct Disk(Vec<u8>, bool);
impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        if self.1 {
            buf.fill(0xa5);
            return Err(IoError);
        }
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

struct ReadLog {
    disk: Disk,
    reads: Vec<(u64, usize)>,
    unreadable: Option<u64>,
}

impl BlockIo for ReadLog {
    fn size_bytes(&self) -> u64 {
        self.disk.size_bytes()
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        self.reads.push((offset, buf.len()));
        if self
            .unreadable
            .is_some_and(|bad| (offset..offset + buf.len() as u64).contains(&bad))
        {
            buf.fill(0xa5);
            return Err(IoError);
        }
        self.disk.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        self.disk.write_at(offset, buf)
    }

    fn flush(&mut self) -> Result<(), IoError> {
        self.disk.flush()
    }
}

#[test]
fn pager_range_batches_contiguous_demand_without_crossing_a_hole_or_cache_hit() {
    const PAGE: usize = 4096;
    let size = 8 * 1024 * 1024;
    let opts = MkfsOptions::default_ufs2(size as u64, 1);
    let disk = ReadLog {
        disk: Disk(vec![0; size], false),
        reads: Vec::new(),
        unreadable: None,
    };
    let mut ufs = format(disk, &opts).unwrap();
    let ino = ufs.create(ufs.root(), b"pages", 0o644, 0, 0).unwrap();
    let payload: Vec<_> = (0..3 * PAGE).map(|pos| 1 + (pos / PAGE) as u8).collect();
    ufs.write(ino, 0, &payload).unwrap();
    ufs.write(ino, (4 * PAGE) as u64, b"tail").unwrap();
    let disk = ufs.unmount().unwrap();
    let mut ufs = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
    let inode = ufs.load_inode(ino).unwrap();
    let frag = ufs.bmap(&inode, 0).unwrap().unwrap();
    let stride = u64::from(ufs.fs.bsize / ufs.fs.fsize);
    assert_eq!(ufs.bmap(&inode, 2).unwrap(), Some(frag + 2 * stride));
    let start = ufs.fs.frag_offset(frag).unwrap();
    let tail_frag = ufs.bmap(&inode, 4).unwrap().unwrap();
    let tail = ufs.fs.frag_offset(tail_frag).unwrap();

    let mut out = vec![0x5a; 5 * PAGE];
    for (from, expected_reads) in [
        (0, vec![(start, 3 * PAGE), (tail, 4)]),
        (
            1,
            vec![
                (start + 1, PAGE - 1),
                (start + (2 * PAGE) as u64, PAGE),
                (tail, 4),
            ],
        ),
    ] {
        if from == 1 {
            ufs.block_data(frag + stride).unwrap();
        }
        ufs.disk.reads.clear();
        let length = 4 * PAGE + 4 - from;
        assert_eq!(ufs.read_pager(ino, from as u64, &mut out), Ok(length));
        assert_eq!(&out[..3 * PAGE - from], &payload[from..]);
        assert!(
            out[3 * PAGE - from..4 * PAGE - from]
                .iter()
                .all(|&b| b == 0)
        );
        assert_eq!(&out[4 * PAGE - from..length], b"tail");
        assert_eq!(out[length + 1], 0x5a);
        assert_eq!(ufs.disk.reads, expected_reads);
        assert!(ufs.blocks.find(frag + stride).is_none());
    }
    ufs.disk.reads.clear();
    assert_eq!(ufs.read_pager_prefix(ino, 0, &mut out, PAGE), Ok(3 * PAGE));
    assert_eq!(ufs.disk.reads, [(start, 3 * PAGE)]);
    ufs.disk.reads.clear();
    assert_eq!(
        ufs.read_pager_prefix(ino, (3 * PAGE) as u64, &mut out, PAGE),
        Ok(PAGE)
    );
    assert!(ufs.disk.reads.is_empty());
    assert!(out[..PAGE].iter().all(|&b| b == 0));
    ufs.disk.reads.clear();
    ufs.disk.unreadable = Some(start + PAGE as u64);
    assert_eq!(ufs.read_pager_prefix(ino, 0, &mut out, PAGE), Ok(PAGE));
    assert_eq!(&out[..PAGE], &payload[..PAGE]);
    assert_eq!(ufs.disk.reads, [(start, 3 * PAGE), (start, PAGE)]);
    ufs.disk.unreadable = Some(start);
    assert!(ufs.read_pager_prefix(ino, 0, &mut out, PAGE).is_err());
}

#[test]
fn rollback_restores_first_preimages_across_overlapping_fragment_writes() {
    let size = 4 * 1024 * 1024;
    let opts = MkfsOptions::default_ufs2(size as u64, 1);
    let mut ufs = format(Disk(vec![0; size], false), &opts).unwrap();
    let ino = ufs.create(ufs.root(), b"prior", 0o644, 0, 0).unwrap();
    let block = ufs.fs.bsize as usize;
    let frag = u64::from(ufs.fs.fsize);
    let before = vec![0x31; block];
    ufs.write(ino, 0, &before).unwrap();
    let inode = ufs.load_inode(ino).unwrap();
    let start = ufs.bmap(&inode, 0).unwrap().unwrap();
    let offset = ufs.fs.frag_offset(start).unwrap();
    ufs.begin_transaction().unwrap();
    for (pos, len) in [(0, 2 * frag), (frag, 2 * frag), (0, block as u64)] {
        ufs.record_undo(offset + pos, len as usize).unwrap();
        ufs.disk
            .write_at(offset + pos, &vec![0x54; len as usize])
            .unwrap();
    }
    ufs.rollback_transaction().unwrap();
    let mut bytes = vec![0; block];
    assert_eq!(ufs.read_pager(ino, 0, &mut bytes), Ok(block));
    assert_eq!(bytes.iter().position(|&b| b != 0x31), None);
}

#[test]
fn rollback_preserves_the_prior_journal_overlay_and_allocation_summary() {
    let size = 8 * 1024 * 1024;
    let opts = MkfsOptions::default_ufs2(size as u64, 1);
    let mut ufs =
        crate::mkfs::format_journaled(Disk(vec![0; size], false), &opts, 1024 * 1024).unwrap();
    let ino = ufs.create(ufs.root(), b"prior", 0o644, 0, 0).unwrap();
    ufs.write(ino, 0, b"prior").unwrap();
    let before = ufs.statfs();
    ufs.begin_transaction().unwrap();
    ufs.write(ino, 4096, b"rolled back").unwrap();
    ufs.rollback_transaction().unwrap();
    assert_eq!(ufs.lookup(ufs.root(), b"prior"), Ok(ino));
    assert_eq!(ufs.statfs(), before);
    assert_eq!(ufs.getattr(ino).unwrap().size, 5);
    let mut bytes = [0; 5];
    assert_eq!(ufs.read_pager(ino, 0, &mut bytes), Ok(5));
    assert_eq!(bytes, *b"prior");
    ufs.verify_allocation().unwrap();
    let disk = ufs.unmount().unwrap();
    let mut reopened = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
    assert_eq!(reopened.lookup(reopened.root(), b"prior"), Ok(ino));
    assert_eq!(reopened.statfs(), before);
    reopened.verify_allocation().unwrap();
}

#[test]
fn resize_frees_follow_rollback_and_checkpoint() {
    let size = 8 * 1024 * 1024;
    let opts = MkfsOptions::default_ufs2(size as u64, 1);
    let mut ufs =
        crate::mkfs::format_journaled(Disk(vec![0; size], false), &opts, 1024 * 1024).unwrap();
    let block = ufs.fs.bsize;
    let root = ufs.root();
    let a = ufs.alloc_block(root, 0, None, block).unwrap();
    let b = ufs.alloc_block(root, 1, None, block).unwrap();
    ufs.sync().unwrap();
    ufs.free_frags(a, block).unwrap();
    ufs.begin_transaction().unwrap();
    ufs.free_frags(b, block).unwrap();
    assert!(ufs.undo.as_ref().unwrap().freed.overlaps(b, 1));
    ufs.rollback_transaction().unwrap();
    assert!(ufs.freed.overlaps(a, 1));
    assert!(!ufs.freed.overlaps(b, 1));
    ufs.resize_transaction(|fs| fs.free_frags(b, block))
        .unwrap();
    assert!(ufs.freed.overlaps(b, 1));
    ufs.sync().unwrap();
    assert!(!ufs.freed.overlaps(a, 1));
    assert!(!ufs.freed.overlaps(b, 1));
}

#[test]
fn impossible_reservation_never_starts_undo_io() {
    let size = 4 * 1024 * 1024;
    let opts = MkfsOptions::default_ufs2(size as u64, 1);
    let mut ufs = format(Disk(vec![0; size], false), &opts).unwrap();
    let ino = ufs.create(ufs.root(), b"mapped", 0o644, 0, 0).unwrap();
    ufs.write(ino, 0, b"record").unwrap();
    ufs.getattr(ino).unwrap();
    ufs.disk.1 = true;
    assert_eq!(ufs.fallocate(ino, 0, size as u64), Err(UfsError::NoSpace));
    assert!(ufs.undo.is_none());
}

#[test]
fn pager_owns_payload_after_first_fill_and_reads_holes_without_io() {
    let size = 8 * 1024 * 1024;
    let opts = MkfsOptions {
        size: size as u64,
        version: 2,
        block_size: 8192,
        fragment_size: 1024,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "pager",
        timestamp: 0,
    };
    let mut ufs = format(Disk(vec![0; size], false), &opts).unwrap();
    let ino = ufs.create(2, b"mapped", 0o644, 0, 0).unwrap();
    ufs.write(ino, 0, &[17; 4096]).unwrap();
    ufs.write(ino, 4096, &[42; 4096]).unwrap();
    ufs.write(ino, 16384, &[33; 5]).unwrap();
    let inode = ufs.load_inode(ino).unwrap();
    let frag = ufs.bmap(&inode, 0).unwrap().unwrap();
    let mut page = [0; 4096];
    ufs.read(ino, 0, &mut page).unwrap();
    assert!(ufs.blocks.find(frag).is_some());
    ufs.disk.1 = true;
    assert_eq!(ufs.read_pager(ino, 4096, &mut page), Ok(4096));
    assert_eq!(page, [42; 4096]);
    assert!(
        ufs.blocks.find(frag).is_none(),
        "managed data left duplicated in block cache"
    );
    assert_eq!(ufs.read_pager(ino, 8192, &mut page), Ok(4096));
    assert_eq!(page, [0; 4096]);
    ufs.disk.1 = false;
    assert_eq!(ufs.read_pager(ino, 0, &mut page), Ok(4096));
    assert_eq!(page, [17; 4096]);
    assert!(ufs.blocks.find(frag).is_none());
    assert_eq!(ufs.read_pager(ino, 16384, &mut page), Ok(5));
    assert_eq!(&page[..5], &[33; 5]);
    assert_eq!(page[5], 17);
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
    let disk = format(Disk(vec![0; size], false), &opts)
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
    let oldest = ufs.blocks.entries[0].data.as_ptr();
    ufs.block_data(101).unwrap();
    assert_eq!(
        ufs.blocks.last().unwrap().data.as_ptr(),
        oldest,
        "a full cache should reuse its oldest buffer"
    );
    // A failed read must never make the stale or partly overwritten bytes visible.
    ufs.disk.1 = true;
    assert!(matches!(ufs.block_data(102), Err(UfsError::Io)));
    assert!(ufs.blocks.find(102).is_none());
    assert!(ufs.blocks.find(38).is_none());
    ufs.disk.1 = false;
    let block = ufs.block_data(102).unwrap().unwrap().to_vec();
    assert_eq!(block, ufs.disk.0[102 * 512..102 * 512 + 4096]);
    ufs.set_block_cache_budget(32 * 4096).unwrap();
    assert_eq!(ufs.blocks.entries.len(), 32);
    assert_eq!(ufs.blocks.entries[0].frag, 71);
    ufs.set_block_cache_budget(64 * 4096).unwrap();
    ufs.begin_transaction().unwrap();
    ufs.rollback_transaction().unwrap();
    assert_eq!(ufs.blocks.capacity, 64);
    assert!(ufs.blocks.entries.is_empty());
}
