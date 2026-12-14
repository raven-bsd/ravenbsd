// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Transport read failures must not become evidence that live objects are free.

use crate::check::{Mode, check};
use crate::mkfs::{MkfsOptions, format};
use crate::{BlockIo, IoError, MountOptions, Ufs, UfsError};
use std::cell::RefCell;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const MIB: u64 = 1024 * 1024;

struct State {
    bytes: Vec<u8>,
    fail_range: Option<(u64, u64)>,
    skip_matches: usize,
    matches: usize,
    faults: usize,
    writes: usize,
}

#[derive(Clone)]
struct Disk(Rc<RefCell<State>>);

impl Disk {
    fn new(bytes: Vec<u8>) -> Self {
        Self(Rc::new(RefCell::new(State {
            bytes,
            fail_range: None,
            skip_matches: 0,
            matches: 0,
            faults: 0,
            writes: 0,
        })))
    }

    fn fail(bytes: Vec<u8>, start: u64, length: u64, skip: usize) -> Self {
        let disk = Self::new(bytes);
        {
            let mut state = disk.0.borrow_mut();
            state.fail_range = Some((start, start + length));
            state.skip_matches = skip;
        }
        disk
    }
}

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.0.borrow().bytes.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        let end = offset.checked_add(buf.len() as u64).ok_or(IoError)?;
        if let Some((start, stop)) = state.fail_range
            && offset < stop
            && start < end
        {
            state.matches += 1;
            if state.matches > state.skip_matches {
                state.faults += 1;
                return Err(IoError);
            }
        }
        buf.copy_from_slice(
            state
                .bytes
                .get(offset as usize..end as usize)
                .ok_or(IoError)?,
        );
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        let end = offset.checked_add(buf.len() as u64).ok_or(IoError)?;
        state
            .bytes
            .get_mut(offset as usize..end as usize)
            .ok_or(IoError)?
            .copy_from_slice(buf);
        state.writes += 1;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn fixture(version: u8) -> (Vec<u8>, [u64; 3], u64) {
    let disk = Disk::new(vec![0; (16 * MIB) as usize]);
    let opts = MkfsOptions {
        size: 16 * MIB,
        version,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "checker-io",
        timestamp: 1_767_225_600,
    };
    let mut ufs = format(disk, &opts).unwrap();
    let root = ufs.root();
    let file = ufs.create(root, b"keeper", 0o644, 0, 0).unwrap();
    ufs.write(file, 0, &vec![0x6b; 20 * 4096]).unwrap();
    ufs.sync().unwrap();
    let inode = ufs.load_inode(file).unwrap();
    let root_inode = ufs.load_inode(root).unwrap();
    let (inode_block, _) = ufs.fs.ino_to_fsba(file).unwrap();
    assert_ne!(inode.ib[0], 0);
    let ranges =
        [inode_block, root_inode.db[0], inode.ib[0]].map(|frag| ufs.fs.frag_offset(frag).unwrap());
    let bsize = u64::from(ufs.fs.bsize);
    let disk = ufs.unmount().unwrap();
    assert!(
        check(&mut disk.clone(), Mode::ReadOnly)
            .unwrap()
            .clean_after
    );
    let bytes = disk.0.borrow().bytes.clone();
    (bytes, ranges, bsize)
}

fn assert_io_without_writes(disk: &Disk, bytes: &[u8], mode: Mode) {
    let result = check(&mut disk.clone(), mode);
    let state = disk.0.borrow();
    assert!(state.faults > 0, "test never reached its read-failure hook");
    assert!(
        matches!(result, Err(UfsError::Io)),
        "{mode:?}: read error converted to {result:?}; writes={}",
        state.writes
    );
    assert_eq!(
        state.writes, 0,
        "image changed after a transport read failure"
    );
    assert_eq!(state.bytes, bytes);
}

fn refusal(point: usize) {
    for version in [1, 2] {
        let (bytes, ranges, bsize) = fixture(version);
        for mode in [Mode::Repair, Mode::ReadOnly] {
            let disk = Disk::fail(bytes.clone(), ranges[point], bsize, 0);
            assert_io_without_writes(&disk, &bytes, mode);
            disk.0.borrow_mut().fail_range = None;
            let mut ufs = Ufs::mount(disk.clone(), MountOptions { read_only: true }).unwrap();
            let keeper = ufs.lookup(ufs.root(), b"keeper").unwrap();
            let mut data = vec![0; 20 * 4096];
            assert_eq!(ufs.read(keeper, 0, &mut data).unwrap(), data.len());
            assert!(data.iter().all(|&byte| byte == 0x6b));
            ufs.unmount().unwrap();
            assert!(
                check(&mut disk.clone(), Mode::ReadOnly)
                    .unwrap()
                    .clean_after
            );
        }
    }
}

#[test]
fn inode_table_read_failure_is_not_an_unallocated_inode() {
    refusal(0);
}

#[test]
fn directory_read_failure_is_not_missing_directory_entries() {
    refusal(1);
}

#[test]
fn indirect_block_read_failure_is_not_a_bad_file_to_clear() {
    refusal(2);
}

#[test]
fn inode_reclamation_must_propagate_a_second_indirect_read_failure() {
    for version in [1, 2] {
        let (bytes, ranges, bsize) = fixture(version);
        let disk = Disk::new(bytes);
        let mut ufs = Ufs::mount(disk.clone(), MountOptions { read_only: false }).unwrap();
        let root = ufs.root();
        ufs.unlink(root, b"keeper").unwrap();
        ufs.unmount().unwrap();
        let bytes = disk.0.borrow().bytes.clone();
        let failed = Disk::fail(bytes.clone(), ranges[2], bsize, 1);
        assert_io_without_writes(&failed, &bytes, Mode::Repair);
        failed.0.borrow_mut().fail_range = None;
        assert!(
            check(&mut failed.clone(), Mode::Repair)
                .unwrap()
                .clean_after
        );
    }
}

#[test]
fn dotdot_repair_must_not_swallow_its_directory_read_error() {
    for version in [1, 2] {
        let (bytes, _, bsize) = fixture(version);
        let disk = Disk::new(bytes);
        let mut ufs = Ufs::mount(disk.clone(), MountOptions { read_only: false }).unwrap();
        let root = ufs.root();
        let leaf = ufs.mkdir(root, b"leaf", 0o755, 0, 0).unwrap();
        let inode = ufs.load_inode(leaf).unwrap();
        let start = ufs.fs.frag_offset(inode.db[0]).unwrap();
        ufs.unmount().unwrap();
        let mut bytes = disk.0.borrow().bytes.clone();
        // The child's dotdot points at itself instead of the real parent.
        bytes[start as usize + 12..start as usize + 16].copy_from_slice(&leaf.to_le_bytes());
        let failed = Disk::new(bytes.clone());
        {
            // Arm only after both scan phases have succeeded, so the error
            // necessarily comes from fix_dotdots, not an earlier directory read.
            let mut handle = failed.clone();
            let mut checker = super::Checker::new(&mut handle, Mode::Repair).unwrap();
            checker.scan_inodes().unwrap();
            checker.scan_directories().unwrap();
            assert_eq!(failed.0.borrow().writes, 0);
            failed.0.borrow_mut().fail_range = Some((start, start + bsize));
            let result = checker.fix_dotdots();
            let state = failed.0.borrow();
            assert!(state.faults > 0, "dotdot read-failure hook was not reached");
            assert_eq!(
                result,
                Err(UfsError::Io),
                "dotdot repair swallowed I/O error"
            );
            assert_eq!(state.writes, 0);
            assert_eq!(state.bytes, bytes);
        }
        failed.0.borrow_mut().fail_range = None;
        assert!(
            check(&mut failed.clone(), Mode::Repair)
                .unwrap()
                .clean_after
        );
    }
}
