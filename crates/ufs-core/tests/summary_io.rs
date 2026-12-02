// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The cylinder-group summary array must be loaded with one bounded read.
//!
//! The 256 MiB product root has ncg=22 and cssize=512. Reading one 16-byte
//! entry per cylinder group turns the mount into 22 synchronous block round
//! trips; this test counts the block-device reads inside the summary area and
//! requires exactly one.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::VecDisk;
use ufs_core::mkfs::{MkfsOptions, format};
use ufs_core::{BlockIo, IoError, MountOptions, Ufs};

const MIB: u64 = 1024 * 1024;
const SBLOCK: usize = 8192;
const O_NCG: usize = 44;
const O_FSIZE: usize = 52;
const O_CSADDR: usize = 1096;

struct CountingDisk {
    inner: VecDisk,
    reads: Rc<RefCell<Vec<(u64, usize)>>>,
}

impl BlockIo for CountingDisk {
    fn size_bytes(&self) -> u64 {
        self.inner.size_bytes()
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        self.reads.borrow_mut().push((offset, buf.len()));
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        self.inner.write_at(offset, buf)
    }

    fn flush(&mut self) -> Result<(), IoError> {
        self.inner.flush()
    }
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().expect("u32"))
}

#[test]
fn summary_array_is_read_in_one_block_call() {
    let size = 256 * MIB;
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
    let disk = ufs.unmount().expect("unmount");

    let ncg = read_u32(&disk.data, SBLOCK + O_NCG);
    let fsize = read_u32(&disk.data, SBLOCK + O_FSIZE);
    let csaddr = read_u32(&disk.data, SBLOCK + O_CSADDR);
    let needed = u64::from(ncg) * 16;
    let base = u64::from(csaddr) * u64::from(fsize);
    assert!(
        ncg > 1,
        "the fixture must have more than one cylinder group"
    );

    let reads = Rc::new(RefCell::new(Vec::new()));
    let counting = CountingDisk {
        inner: disk,
        reads: Rc::clone(&reads),
    };
    let mounted = Ufs::mount(counting, MountOptions { read_only: false }).expect("mount");
    assert!(mounted.statfs().blocks > 0);

    let summary_reads: Vec<(u64, usize)> = reads
        .borrow()
        .iter()
        .copied()
        .filter(|(offset, len)| *offset >= base && *offset + *len as u64 <= base + needed)
        .collect();
    assert_eq!(
        summary_reads.len(),
        1,
        "expected one summary read covering {needed} bytes at {base} (ncg={ncg} fsize={fsize} csaddr={csaddr}), saw {summary_reads:?}"
    );
    let (offset, len) = summary_reads[0];
    assert_eq!(offset, base);
    assert!(len as u64 >= needed, "summary read was only {len} bytes");
}
