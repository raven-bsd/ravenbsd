// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Sequential phase-1 I/O must be bounded and must not omit uninitialized slots.
use super::*;
use crate::IoError;
use crate::mkfs::{MkfsOptions, format};

struct Disk {
    bytes: Vec<u8>,
    reads: Vec<(u64, usize)>,
    fail_at: Option<u64>,
    writes: usize,
}

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let end = offset.checked_add(buf.len() as u64).ok_or(IoError)?;
        self.reads.push((offset, buf.len()));
        if self.fail_at.is_some_and(|at| offset <= at && at < end) {
            return Err(IoError);
        }
        buf.copy_from_slice(
            self.bytes
                .get(offset as usize..end as usize)
                .ok_or(IoError)?,
        );
        Ok(())
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let end = offset.checked_add(buf.len() as u64).ok_or(IoError)?;
        self.bytes
            .get_mut(offset as usize..end as usize)
            .ok_or(IoError)?
            .copy_from_slice(buf);
        self.writes += 1;
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn fixture(version: u8, bsize: u32) -> Disk {
    let opts = MkfsOptions {
        size: 16 * 1024 * 1024,
        version,
        block_size: bsize,
        fragment_size: bsize / 8,
        bytes_per_inode: 4096.max(bsize / 8),
        minfree: 5,
        label: "checker-read-ahead",
        timestamp: 1_767_225_600,
    };
    let disk = Disk {
        bytes: vec![0; opts.size as usize],
        reads: Vec::new(),
        fail_at: None,
        writes: 0,
    };
    let mut disk = format(disk, &opts).unwrap().unmount().unwrap();
    disk.reads.clear();
    disk.writes = 0;
    disk
}

#[test]
fn phase1_batches_every_inode_table_without_crossing_a_group_or_data_boundary() {
    for version in [1, 2] {
        for bsize in [4096, 8192, 16384, 32768, 65536] {
            let mut disk = fixture(version, bsize);
            let original = disk.bytes.clone();
            let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
            let fs = checker.fs.clone();
            checker.disk.reads.clear();
            checker.scan_inodes().unwrap();
            assert!(checker.findings.is_empty());
            let batch_blocks = (56u64 * 1024).div_ceil(u64::from(bsize));
            let table_blocks = u64::from(fs.ipg).div_ceil(u64::from(fs.inopb));
            let expected = u64::from(fs.ncg) * table_blocks.div_ceil(batch_blocks);
            assert_eq!(
                checker.disk.reads.len() as u64,
                expected,
                "UFS{version} bsize={bsize}: phase 1 still reads one block per IPC"
            );
            for &(start, length) in &checker.disk.reads {
                assert!(length > 0 && length <= 65536);
                assert_eq!(length % bsize as usize, 0);
                assert!(
                    (0..fs.ncg).any(|cg| {
                        let first = fs.frag_offset(fs.cgimin(cg).unwrap()).unwrap();
                        let end = first + table_blocks * u64::from(bsize);
                        let data = fs
                            .frag_offset(fs.cgstart(cg).unwrap() + fs.dblkno as u64)
                            .unwrap();
                        first <= start && start + length as u64 <= end.min(data)
                    }),
                    "read crosses inode table boundary: {start}+{length}"
                );
            }
            for cg in 0..fs.ncg {
                let first = fs.frag_offset(fs.cgimin(cg).unwrap()).unwrap();
                let end = first + table_blocks * u64::from(bsize);
                let mut next = first;
                for &(start, length) in checker
                    .disk
                    .reads
                    .iter()
                    .filter(|&&(start, _)| first <= start && start < end)
                {
                    assert_eq!(start, next, "gap or duplicate read in inode table {cg}");
                    next += length as u64;
                }
                assert_eq!(next, end, "inode table {cg} was not fully inspected");
            }
            assert_eq!(checker.disk.writes, 0);
            assert_eq!(checker.disk.bytes, original);
        }
    }
}

#[test]
fn phase1_still_finds_corruption_in_the_final_inode_of_every_group() {
    for version in [1, 2] {
        let mut disk = fixture(version, 4096);
        let fs = ffs_vfsops::probe(&mut disk).unwrap();
        let mut victims = Vec::new();
        for cg in 0..fs.ncg {
            let ino = (cg + 1) * fs.ipg - 1;
            let (block, slot) = fs.ino_to_fsba(ino).unwrap();
            let start = fs.frag_offset(block).unwrap() as usize + slot * fs.inode_size();
            // mode==nlink==0 with nonzero size is partially allocated, even beyond
            // cg_initediblk or the allocation bitmap's last live inode.
            write_u64_at(
                &mut disk.bytes,
                start + if version == 2 { 16 } else { 8 },
                1,
            )
            .unwrap();
            victims.push(ino);
        }
        let original = disk.bytes.clone();
        let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
        checker.scan_inodes().unwrap();
        for &ino in &victims {
            assert!(
                checker
                    .findings
                    .iter()
                    .any(|f| f.inode == Some(ino) && f.problem == Problem::PartiallyAllocatedInode)
            );
        }
        assert_eq!(checker.disk.writes, 0);
        assert_eq!(checker.disk.bytes, original);
        drop(checker);
        // The real recovery entry point must not bypass these slots either.
        let mut dirty = fs;
        dirty.set_clean_raw(0);
        ffs_vfsops::write_superblock(&mut disk, &dirty).unwrap();
        disk.writes = 0;
        let original = disk.bytes.clone();
        let recovery = recover(&mut disk, true).unwrap();
        assert!(matches!(recovery, Recovery::Refused { findings } if findings >= victims.len()));
        assert_eq!(disk.writes, 0);
        assert_eq!(disk.bytes, original);
    }
}

#[test]
fn read_ahead_transport_error_is_fatal_and_never_uses_partial_bytes() {
    for version in [1, 2] {
        for mode in [Mode::Repair, Mode::ReadOnly] {
            let mut disk = fixture(version, 4096);
            let original = disk.bytes.clone();
            let mut checker = Checker::new(&mut disk, mode).unwrap();
            let at = checker
                .fs
                .frag_offset(checker.fs.cgimin(0).unwrap())
                .unwrap()
                + 4096;
            checker.disk.fail_at = Some(at);
            assert_eq!(checker.scan_inodes(), Err(UfsError::Io));
            assert!(
                checker.findings.is_empty(),
                "transport error became corruption"
            );
            assert_eq!(checker.disk.writes, 0);
            assert_eq!(checker.disk.bytes, original);
        }
    }
}
