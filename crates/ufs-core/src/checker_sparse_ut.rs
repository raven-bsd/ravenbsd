// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Sparse logical spans must not become physical allocation or shift the tail.

use super::*;
use crate::mkfs::{MkfsOptions, format, format_journaled};
use crate::{IoError, MountOptions, Ufs};

struct Disk {
    bytes: Vec<u8>,
    reads: usize,
    writes: usize,
    fail_read: Option<u64>,
}

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        self.reads += 1;
        if self.fail_read == Some(offset) {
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

fn image(version: u8, bsize: u32, frag: u32, journal: bool) -> Ufs<Disk> {
    let opts = MkfsOptions {
        size: 16 * 1024 * 1024,
        version,
        block_size: bsize,
        fragment_size: bsize / frag,
        bytes_per_inode: 4096.max(bsize / frag),
        minfree: 5,
        label: "checker-sparse",
        timestamp: 1_767_225_600,
    };
    let disk = Disk {
        bytes: vec![0; opts.size as usize],
        reads: 0,
        writes: 0,
        fail_read: None,
    };
    if journal {
        format_journaled(disk, &opts, 1024 * 1024).unwrap()
    } else {
        format(disk, &opts).unwrap()
    }
}

fn root_start(fs: &Superblock, level: u8) -> u64 {
    (1..level).fold(12, |start, depth| start + fs.nindir().pow(u32::from(depth)))
}

fn sparse_image(
    version: u8,
    bsize: u32,
    frag: u32,
    level: u8,
    journal: bool,
    interior_hole: bool,
) -> (Disk, Ino, Ino, u64, u64) {
    let mut ufs = image(version, bsize, frag, journal);
    let file = ufs.create(ufs.root(), b"sparse", 0o644, 0, 0).unwrap();
    let lbn = root_start(&ufs.fs, level)
        + if interior_hole {
            ufs.fs.nindir().pow(u32::from(level - 1)) + 3
        } else {
            0
        };
    let offset = lbn * u64::from(bsize) + 123;
    assert_eq!(ufs.write(file, offset, b"TAIL").unwrap(), 4);
    let neighbor = ufs.create(ufs.root(), b"neighbor", 0o644, 0, 0).unwrap();
    ufs.write(neighbor, 0, b"nearby live").unwrap();
    ufs.verify_allocation().unwrap();
    let blocks = ufs.getattr(file).unwrap().blocks;
    (ufs.unmount().unwrap(), file, neighbor, offset, blocks)
}

fn assert_payloads(disk: Disk, file: Ino, neighbor: Ino, offset: u64, blocks: u64) {
    let mut ufs = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
    assert_eq!(ufs.lookup(ufs.root(), b"sparse").unwrap(), file);
    assert_eq!(ufs.getattr(file).unwrap().blocks, blocks);
    let mut tail = [0; 4];
    assert_eq!(ufs.read(file, offset, &mut tail).unwrap(), 4);
    assert_eq!(&tail, b"TAIL");
    let mut hole = [0xff; 4];
    assert_eq!(ufs.read(file, offset - 123, &mut hole).unwrap(), 4);
    assert_eq!(hole, [0; 4]);
    assert_eq!(ufs.lookup(ufs.root(), b"neighbor").unwrap(), neighbor);
    let mut bytes = [0; 11];
    assert_eq!(ufs.read(neighbor, 0, &mut bytes).unwrap(), 11);
    assert_eq!(&bytes, b"nearby live");
}

fn clean_matrix(level: u8) {
    for version in [1, 2] {
        for bsize in [4096, 8192] {
            for frag in [1, 2, 4, 8] {
                let (mut disk, file, neighbor, offset, blocks) =
                    sparse_image(version, bsize, frag, level, false, false);
                assert_eq!(
                    blocks,
                    (u64::from(level) + 1) * u64::from(bsize / 512),
                    "each indirect level and its data tail own a full block"
                );
                let before = disk.bytes.clone();
                let writes = disk.writes;
                let report = check(&mut disk, Mode::ReadOnly).unwrap();
                assert!(
                    report.clean_after,
                    "{version}/{bsize}/{frag}/{level}: {report:?}"
                );
                assert_eq!(disk.bytes, before);
                assert_eq!(disk.writes, writes);
                assert_payloads(disk, file, neighbor, offset, blocks);
            }
        }
    }
}

#[test]
fn single_indirect_sparse_control() {
    clean_matrix(1);
}

#[test]
fn absent_single_root_before_double_preserves_fragment_accounting() {
    clean_matrix(2);
}

#[test]
fn absent_prior_roots_before_triple_preserve_fragment_accounting() {
    clean_matrix(3);
}

#[test]
fn repair_preserves_valid_sparse_tail_and_live_neighbor() {
    for version in [1, 2] {
        for level in [2, 3] {
            for journal in [false, true] {
                let (mut disk, file, neighbor, offset, blocks) =
                    sparse_image(version, 4096, 8, level, journal, false);
                let report = check(&mut disk, Mode::Repair).unwrap();
                assert!(
                    report.clean_after && report.findings.is_empty(),
                    "{report:?}"
                );
                assert_payloads(disk, file, neighbor, offset, blocks);
            }
        }
    }
}

#[test]
fn interior_holes_advance_by_logical_subtree_capacity() {
    for version in [1, 2] {
        for level in [2, 3] {
            let (mut disk, file, neighbor, offset, blocks) =
                sparse_image(version, 4096, 8, level, false, true);
            assert!(check(&mut disk, Mode::ReadOnly).unwrap().clean_after);
            assert_payloads(disk, file, neighbor, offset, blocks);
        }
    }
}

#[test]
fn reclamation_releases_exact_sparse_ownership_not_neighbor_fragments() {
    for version in [1, 2] {
        for level in [2, 3] {
            let (mut disk, file, neighbor, _, _) =
                sparse_image(version, 4096, 8, level, false, true);
            let before = disk.bytes.clone();
            let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
            checker.scan_inodes().unwrap();
            assert!(checker.findings.is_empty(), "{:?}", checker.findings);
            let inode = checker.read_inode(file).unwrap();
            let adjacent = checker.read_inode(neighbor).unwrap().db[0] as usize;
            let owners = checker.owners.clone();
            checker.release_inode_blocks(file, &inode).unwrap();
            let released: u64 = owners
                .iter()
                .zip(&checker.owners)
                .map(|(&old, &new)| u64::from(old - new))
                .sum();
            assert_eq!(released, inode.blocks / u64::from(checker.fs.fsize / 512));
            assert_eq!(checker.owners[adjacent], owners[adjacent]);
            assert_eq!(checker.disk.bytes, before);
        }
    }
}

fn invalid_subtree(version: u8) -> (Disk, Ino, Ino, u64, u64) {
    let (mut disk, file, neighbor, _, _) = sparse_image(version, 4096, 8, 2, false, true);
    let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
    let root = checker.read_inode(file).unwrap().ib[1];
    let mut data = checker.read_fs_block(root).unwrap();
    let invalid = checker.fs.size + u64::from(checker.fs.frag);
    write_pointer_to(&mut data, 0, invalid, checker.fs.ptr_size()).unwrap();
    checker.write_fs_block(root, &data).unwrap();
    let needed = checker.fs.nindir() + 4;
    (disk, file, neighbor, root, needed)
}

#[test]
fn invalid_skipped_subtree_does_not_shift_the_valid_tail_scan() {
    for version in [1, 2] {
        let (mut disk, file, _, root, needed) = invalid_subtree(version);
        let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
        let inode = checker.read_inode(file).unwrap();
        let start = root_start(&checker.fs, 2);
        let mut walk = IndirectWalk {
            ino: file,
            size: inode.size,
            next_lbn: start,
            expected: 0,
            clear: false,
        };
        checker.walk_indirect(&mut walk, 2, root, needed).unwrap();
        assert!(walk.clear, "invalid subtree was not reported");
        assert_eq!(walk.next_lbn, start + needed);
        // Two metadata levels and the indirect data tail all own full blocks.
        assert_eq!(walk.expected, 3 * u64::from(checker.fs.frag));
    }
}

#[test]
fn invalid_skipped_subtree_release_preserves_neighbor_ownership() {
    for version in [1, 2] {
        let (mut disk, file, neighbor, root, needed) = invalid_subtree(version);
        let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
        let inode = checker.read_inode(file).unwrap();
        let adjacent = checker.read_inode(neighbor).unwrap().db[0];
        checker.reserve_block(adjacent);
        let before = checker.owners.clone();
        let data = checker.read_fs_block(root).unwrap();
        let leaf = read_pointer_from(&data, 1, checker.fs.ptr_size()).unwrap();
        let data = checker.read_fs_block(leaf).unwrap();
        let tail = read_pointer_from(&data, 3, checker.fs.ptr_size()).unwrap();
        assert_ne!(tail, 0);
        for block in [root, leaf] {
            for part in 0..checker.fs.frag {
                checker.reserve_block(block + u64::from(part));
            }
        }
        for part in 0..checker.fs.frag {
            checker.reserve_block(tail + u64::from(part));
        }
        checker.release_extent(root, checker.fs.frag);
        let mut next = root_start(&checker.fs, 2);
        checker
            .walk_indirect_release(2, root, needed, inode.size, &mut next)
            .unwrap();
        assert_eq!(next, root_start(&checker.fs, 2) + needed);
        assert_eq!(
            checker.owners, before,
            "reclamation stole a live neighbor reservation"
        );
    }
}

#[test]
fn sparse_indirect_transport_failure_aborts_without_disk_mutation() {
    for version in [1, 2] {
        for level in [2, 3] {
            let (mut disk, file, _, _, _) = sparse_image(version, 4096, 8, level, false, false);
            let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
            let root = checker.read_inode(file).unwrap().ib[level as usize - 1];
            let offset = checker.fs.frag_offset(root).unwrap();
            for mode in [Mode::Repair, Mode::ReadOnly] {
                let before = disk.bytes.clone();
                let writes = disk.writes;
                disk.fail_read = Some(offset);
                assert_eq!(check(&mut disk, mode), Err(UfsError::Io));
                assert_eq!(disk.writes, writes);
                assert_eq!(disk.bytes, before);
                disk.fail_read = None;
            }
        }
    }
}
