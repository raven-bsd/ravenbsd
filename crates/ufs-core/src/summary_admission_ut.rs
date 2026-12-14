// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Writable summary admission must fail before publishing mount metadata.

use super::*;
use crate::mkfs::{MkfsOptions, format, format_journaled};
use crate::{IoError, MountOptions, Ufs};

struct Disk {
    bytes: Vec<u8>,
    reads: Vec<(u64, usize)>,
    writes: usize,
    fail_at: Option<u64>,
}

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        self.reads.push((offset, buf.len()));
        if self.fail_at == Some(offset) {
            return Err(IoError);
        }
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        buf.copy_from_slice(self.bytes.get(start..end).ok_or(IoError)?);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        self.writes += 1;
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        self.bytes
            .get_mut(start..end)
            .ok_or(IoError)?
            .copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn fixture(version: u8, bsize: u32, frag: u32, journal: bool) -> (Disk, Superblock) {
    let opts = MkfsOptions {
        size: 16 * 1024 * 1024,
        version,
        block_size: bsize,
        fragment_size: bsize / frag,
        bytes_per_inode: 4096.max(bsize / frag),
        minfree: 5,
        label: "summary-admission",
        timestamp: 1_767_225_600,
    };
    let disk = Disk {
        bytes: vec![0; opts.size as usize],
        reads: Vec::new(),
        writes: 0,
        fail_at: None,
    };
    let ufs = if journal {
        format_journaled(disk, &opts, 1024 * 1024).unwrap()
    } else {
        format(disk, &opts).unwrap()
    };
    let mut disk = ufs.unmount().unwrap();
    let fs = probe(&mut disk).unwrap();
    disk.reads.clear();
    disk.writes = 0;
    (disk, fs)
}

fn set_counter(disk: &mut Disk, fs: &Superblock, cg: u32, field: usize, value: u32) {
    let offset = fs.frag_offset(u64::from(fs.csaddr)).unwrap() as usize + cg as usize * 16 + field;
    disk.bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn refused_without_writes(mut disk: Disk) {
    let before = disk.bytes.clone();
    let result = Ufs::mount(&mut disk, MountOptions { read_only: false }).map(|_| ());
    assert!(matches!(result, Err(UfsError::Corrupt(_))), "{result:?}");
    assert_eq!(disk.writes, 0);
    assert_eq!(disk.bytes, before);
}

#[test]
fn negative_counters_are_rejected_before_mount_writes() {
    for version in [1, 2] {
        for field in [0, 4, 8, 12] {
            let (mut disk, fs) = fixture(version, 4096, 8, false);
            set_counter(&mut disk, &fs, 0, field, u32::MAX);
            refused_without_writes(disk);
        }
    }
}

#[test]
fn free_counter_capacity_covers_each_field_and_their_combination() {
    for version in [1, 2] {
        for fields in [0, 1, 2] {
            let (mut disk, fs) = fixture(version, 4096, 8, false);
            set_counter(&mut disk, &fs, 0, 4, 0);
            set_counter(&mut disk, &fs, 0, 12, 0);
            match fields {
                0 => set_counter(&mut disk, &fs, 0, 4, fs.fpg / fs.frag + 1),
                1 => set_counter(&mut disk, &fs, 0, 12, fs.fpg + 1),
                _ => {
                    set_counter(&mut disk, &fs, 0, 4, fs.fpg / fs.frag);
                    set_counter(&mut disk, &fs, 0, 12, fs.frag);
                }
            }
            refused_without_writes(disk);
        }
    }
}

#[test]
fn last_group_is_bounded_by_actual_remaining_fragments() {
    for version in [1, 2] {
        let (mut disk, fs) = fixture(version, 4096, 8, false);
        let cg = fs.ncg - 1;
        let capacity = fs.size - fs.cgbase(cg).unwrap();
        assert!(
            capacity < u64::from(fs.fpg),
            "fixture lacks a partial last group"
        );
        set_counter(&mut disk, &fs, cg, 4, 0);
        set_counter(&mut disk, &fs, cg, 12, capacity as u32 + 1);
        refused_without_writes(disk);
    }
}

#[test]
fn inode_counters_are_bounded_individually_and_in_combination() {
    for version in [1, 2] {
        for (dirs, free) in [(0, 1), (1, 0), (0, 0)] {
            let (mut disk, fs) = fixture(version, 4096, 8, false);
            let (dirs, free) = if (dirs, free) == (0, 0) {
                (fs.ipg, 1)
            } else {
                (dirs * (fs.ipg + 1), free * (fs.ipg + 1))
            };
            set_counter(&mut disk, &fs, 0, 0, dirs);
            set_counter(&mut disk, &fs, 0, 8, free);
            refused_without_writes(disk);
        }
    }
}

#[test]
fn valid_geometry_matrix_keeps_one_bounded_summary_read() {
    for version in [1, 2] {
        for bsize in [4096, 8192] {
            for frag in [1, 2, 4, 8] {
                for journal in [false, true] {
                    let (mut disk, fs) = fixture(version, bsize, frag, journal);
                    let base = fs.frag_offset(u64::from(fs.csaddr)).unwrap();
                    let cs = load_summaries(&mut disk, &fs).unwrap();
                    assert_eq!(cs.len(), fs.ncg as usize);
                    assert_eq!(disk.reads, [(base, fs.ncg as usize * 16)]);
                    assert_eq!(disk.writes, 0);
                    let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
                    ufs.verify_allocation().unwrap();
                }
            }
        }
    }
}

#[test]
fn readonly_mount_does_not_consume_allocation_summaries() {
    for version in [1, 2] {
        let (mut disk, fs) = fixture(version, 4096, 8, false);
        let base = fs.frag_offset(u64::from(fs.csaddr)).unwrap();
        disk.fail_at = Some(base);
        let before = disk.bytes.clone();
        {
            let mut ufs = Ufs::mount(&mut disk, MountOptions { read_only: true }).unwrap();
            ufs.getattr(ufs.root()).unwrap();
        }
        assert!(disk.reads.iter().all(|&(offset, _)| offset != base));
        assert_eq!(disk.writes, 0);
        assert_eq!(disk.bytes, before);
    }
}

#[test]
fn writable_summary_transport_error_propagates_before_writes() {
    for version in [1, 2] {
        let (mut disk, fs) = fixture(version, 4096, 8, false);
        disk.fail_at = Some(fs.frag_offset(u64::from(fs.csaddr)).unwrap());
        let before = disk.bytes.clone();
        let result = Ufs::mount(&mut disk, MountOptions { read_only: false }).map(|_| ());
        assert_eq!(result, Err(UfsError::Io));
        assert_eq!(disk.writes, 0);
        assert_eq!(disk.bytes, before);
    }
}
