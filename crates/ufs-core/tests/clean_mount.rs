// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The clean-mount fast path must not scan the whole image.
//!
//! `ffs_mountfs` trusts a clean `fs_clean` superblock with no dirty journal and
//! leaves the full inode/bitmap scan to fsck. The 256 MiB product root used to
//! perform 4456 block reads on every mount; this test counts the reads and
//! requires the clean path to stay at the superblock/journal probes.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::VecDisk;
use ufs_core::check::{Recovery, recover};
use ufs_core::mkfs::{MkfsOptions, format, format_journaled};
use ufs_core::{BlockIo, IoError};

const MIB: u64 = 1024 * 1024;
const SBLOCK: usize = 8192;
const O_CLEAN: usize = 209;

struct CountingDisk {
    inner: VecDisk,
    reads: Rc<RefCell<u64>>,
    read_bytes: Rc<RefCell<u64>>,
}

impl BlockIo for CountingDisk {
    fn size_bytes(&self) -> u64 {
        self.inner.size_bytes()
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        *self.reads.borrow_mut() += 1;
        *self.read_bytes.borrow_mut() += buf.len() as u64;
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        self.inner.write_at(offset, buf)
    }

    fn flush(&mut self) -> Result<(), IoError> {
        self.inner.flush()
    }
}

fn formatted(size: u64) -> VecDisk {
    let opts = MkfsOptions {
        size,
        version: 2,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "s786",
        timestamp: 1_767_225_600,
    };
    let disk = VecDisk::new(vec![0u8; usize::try_from(size).expect("size")]);
    let ufs = format(disk, &opts).expect("format");
    ufs.unmount().expect("unmount")
}

#[test]
fn clean_superblock_skips_the_full_scan() {
    let size = 256 * MIB;
    let mut disk = formatted(size);
    disk.data[SBLOCK + O_CLEAN] = 0x01;
    let reads = Rc::new(RefCell::new(0));
    let mut counting = CountingDisk {
        inner: disk,
        reads: Rc::clone(&reads),
        read_bytes: Rc::new(RefCell::new(0)),
    };
    let recovery = recover(&mut counting, false).expect("recover");
    assert_eq!(recovery, Recovery::Clean);
    assert!(
        *reads.borrow() <= 8,
        "clean mount performed {} reads",
        *reads.borrow()
    );
}

#[test]
fn dirty_superblock_still_scans() {
    let size = 256 * MIB;
    let mut disk = formatted(size);
    disk.data[SBLOCK + O_CLEAN] = 0x00;
    let read_bytes = Rc::new(RefCell::new(0));
    let mut counting = CountingDisk {
        inner: disk,
        reads: Rc::new(RefCell::new(0)),
        read_bytes: Rc::clone(&read_bytes),
    };
    let _ = recover(&mut counting, false).expect("recover");
    assert!(
        // Sequential inode reads may be batched. Protect the scan volume,
        // not an incidental number of transport round trips. Per-table byte
        // coverage and detection beyond initialized frontiers are also asserted
        // by check::read_ahead_tests, including the recovery entry point.
        *read_bytes.borrow() > 1000 * 4096,
        "dirty mount only read {} bytes",
        *read_bytes.borrow()
    );
}

#[test]
fn clean_journal_mount_only_reads_superblock_and_journal_headers() {
    let size = 256 * MIB;
    let opts = MkfsOptions {
        size,
        version: 2,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "clean-log",
        timestamp: 1_767_225_600,
    };
    let disk = VecDisk::new(vec![0; size as usize]);
    let disk = format_journaled(disk, &opts, MIB)
        .unwrap()
        .unmount()
        .unwrap();
    for read_only in [false, true] {
        let reads = Rc::new(RefCell::new(0));
        let read_bytes = Rc::new(RefCell::new(0));
        let mut counting = CountingDisk {
            inner: VecDisk::new(disk.data.clone()),
            reads: Rc::clone(&reads),
            read_bytes: Rc::clone(&read_bytes),
        };
        assert_eq!(recover(&mut counting, read_only).unwrap(), Recovery::Clean);
        eprintln!(
            "clean journal: ro={read_only} reads={} bytes={}",
            reads.borrow(),
            read_bytes.borrow()
        );
        assert!(
            *reads.borrow() <= 8 && *read_bytes.borrow() <= 64 * 1024,
            "clean journal mount scanned: reads={} bytes={}",
            reads.borrow(),
            read_bytes.borrow()
        );
    }
    // A configured but empty journal does not make an unclean superblock trustworthy.
    let mut dirty = CountingDisk {
        inner: VecDisk::new(disk.data.clone()),
        reads: Rc::new(RefCell::new(0)),
        read_bytes: Rc::new(RefCell::new(0)),
    };
    dirty.inner.data[SBLOCK + O_CLEAN] = 0;
    recover(&mut dirty, true).unwrap();
    assert!(*dirty.read_bytes.borrow() > 1000 * 4096);

    // A clean superblock must never bypass journal validation.
    let mut corrupt = disk;
    let start = u64::from_le_bytes(corrupt.data[SBLOCK + 872..SBLOCK + 880].try_into().unwrap())
        as usize
        * 512;
    corrupt.data[start..start + 1024].fill(0xff);
    for read_only in [false, true] {
        assert!(recover(&mut corrupt, read_only).is_err());
    }
}
