// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VF-15 transaction tests: a failed resize must leave the old EOF and bytes untouched.

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{VecDisk, load_gz, read_all, vectors_dir};
use ufs_core::mkfs::{MkfsOptions, format, format_journaled};
use ufs_core::{BlockIo, Ino, IoError, MountOptions, Ufs, UfsError};

/// A shared image whose writes can be cut after a limit, keeping the bytes visible to the test.
struct CutSharedDisk {
    data: Rc<RefCell<Vec<u8>>>,
    writes: Rc<Cell<usize>>,
    reads: Rc<Cell<usize>>,
    /// Fail exactly the write at this ordinal, once; later writes (the rollback) succeed.
    fail_at: Rc<Cell<Option<usize>>>,
    /// Fail exactly the read at this ordinal, once.
    fail_read_at: Rc<Cell<Option<usize>>>,
}

impl CutSharedDisk {
    fn new(data: Rc<RefCell<Vec<u8>>>) -> Self {
        Self {
            data,
            writes: Rc::new(Cell::new(0)),
            reads: Rc::new(Cell::new(0)),
            fail_at: Rc::new(Cell::new(None)),
            fail_read_at: Rc::new(Cell::new(None)),
        }
    }
}

impl BlockIo for CutSharedDisk {
    fn size_bytes(&self) -> u64 {
        self.data.borrow().len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        if self.fail_read_at.get() == Some(self.reads.get()) {
            self.fail_read_at.set(None);
            return Err(IoError);
        }
        let data = self.data.borrow();
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        let source = data.get(start..end).ok_or(IoError)?;
        buf.copy_from_slice(source);
        self.reads.set(self.reads.get() + 1);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        if self.fail_at.get() == Some(self.writes.get()) {
            self.fail_at.set(None);
            return Err(IoError);
        }
        let mut data = self.data.borrow_mut();
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        let target = data.get_mut(start..end).ok_or(IoError)?;
        target.copy_from_slice(buf);
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| (index.wrapping_mul(37) ^ 0x5a) as u8)
        .collect()
}

fn remount(data: &Rc<RefCell<Vec<u8>>>) -> Ufs<VecDisk> {
    let image = data.borrow().clone();
    Ufs::mount(VecDisk::new(image), MountOptions { read_only: false }).expect("remount")
}

#[test]
fn a_failed_shrink_keeps_the_old_eof_and_bytes() {
    // Try every cut from the first write through the end of the transaction. A resize that
    // reports an error must leave the old size and bytes; one that succeeds may publish the new
    // size.
    let mut saw_failure = false;
    for cut in 1..=8usize {
        let image = load_gz(&vectors_dir().join("golden").join("ufs2-b4096.img.gz"));
        let data = Rc::new(RefCell::new(image));
        let disk = CutSharedDisk::new(Rc::clone(&data));
        let writes = Rc::clone(&disk.writes);
        let fail_at = Rc::clone(&disk.fail_at);
        let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).expect("mount");
        let bsize = ufs.statfs().block_size as usize;
        let old_size = 2 * bsize;
        let bytes = pattern(old_size);
        let ino = ufs.alloc_inode(2, 0o100644).expect("alloc inode");
        ufs.write(ino, 0, &bytes).expect("write");
        ufs.sync().expect("sync");
        let before = writes.get();
        fail_at.set(Some(before.saturating_add(cut)));
        let result = ufs.truncate(ino, (bsize + 100) as u64);
        let expected_size = (bsize + 100) as u64;
        if result.is_err() {
            saw_failure = true;
            let mut check = remount(&data);
            let size = check.getattr(ino).expect("stat after failure").size;
            assert_eq!(
                size, old_size as u64,
                "cut {cut}: a failed resize changed the on-disk EOF"
            );
            assert_eq!(
                read_all(&mut check, ino, old_size as u64).expect("read after failure"),
                bytes,
                "cut {cut}: a failed resize changed bytes still inside the old EOF"
            );
        } else {
            let mut check = remount(&data);
            assert_eq!(
                check.getattr(ino).expect("stat after success").size,
                expected_size,
                "cut {cut}: a successful resize published the wrong EOF"
            );
        }
        // The failed mount is not reused; dropping it performs no further writes.
    }
    assert!(saw_failure, "the cut range never forced a resize failure");
}

const MIB: u64 = 1024 * 1024;
const STAMP: i64 = 1_767_225_600;

fn matrix_options(size: u64, version: u8) -> MkfsOptions<'static> {
    MkfsOptions {
        size,
        version,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "vf15",
        timestamp: STAMP,
    }
}

/// Build a clean image carrying one file of `size` bytes and return the image and inode.
fn matrix_base(version: u8, journaled: bool, size: u64) -> (Vec<u8>, Ino) {
    let total = 17 * MIB;
    let opts = matrix_options(total, version);
    let disk = VecDisk::new(vec![0u8; total as usize]);
    let mut ufs = if journaled {
        format_journaled(disk, &opts, MIB).expect("format journaled")
    } else {
        format(disk, &opts).expect("format")
    };
    let file = ufs
        .create(ufs.root(), b"victim", 0o644, 0, 0)
        .expect("create victim");
    ufs.write(file, 0, &pattern(size as usize)).expect("write");
    ufs.sync().expect("sync");
    (ufs.unmount().expect("unmount").data, file)
}

/// Count the writes a successful resize (and its journal commit) performs on a clean mount.
fn resize_writes(image: &[u8], ino: Ino, size: u64, journaled: bool) -> usize {
    let data = Rc::new(RefCell::new(image.to_vec()));
    let disk = CutSharedDisk::new(Rc::clone(&data));
    let writes = Rc::clone(&disk.writes);
    let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).expect("mount");
    let before = writes.get();
    ufs.truncate(ino, size).expect("clean resize");
    if journaled {
        ufs.sync().expect("clean sync");
    }
    writes.get() - before
}

/// Whether a cut leaves the committed new state or the old state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    New,
    Old,
}

/// R04/VF-15 matrix: UFS1 and UFS2, journal off and on, shrink and grow, every write cut.
///
/// A precommit failure must restore the live old size and bytes, and the remount must see the
/// same state. A postcommit failure is committed by the journal, so the remount must see the new
/// size and bytes after replay. A success must publish exactly the new size. With a journal the
/// commit happens in `sync`, so the cut range covers both calls and a precommit sync failure
/// leaves the old on-disk state.
#[test]
fn resize_failure_matrix_preserves_old_state_or_commits_postcommit() {
    let mut saw_precommit = 0;
    let mut saw_postcommit = 0;
    for version in [1u8, 2] {
        for journaled in [false, true] {
            for grow in [false, true] {
                let (old_size, new_size) = if grow {
                    (4096u64 + 100, 8192u64)
                } else {
                    (8192u64, 4096u64 + 100)
                };
                let (base, ino) = matrix_base(version, journaled, old_size);
                let total = resize_writes(&base, ino, new_size, journaled);
                for cut in 0..=total {
                    let data = Rc::new(RefCell::new(base.clone()));
                    let disk = CutSharedDisk::new(Rc::clone(&data));
                    let writes = Rc::clone(&disk.writes);
                    let fail_at = Rc::clone(&disk.fail_at);
                    let mut ufs =
                        Ufs::mount(disk, MountOptions { read_only: false }).expect("mount");
                    let before = writes.get();
                    fail_at.set(Some(before.saturating_add(cut)));
                    let resize = ufs.truncate(ino, new_size);
                    let (outcome, detail) = match resize {
                        Ok(()) => {
                            assert_eq!(
                                ufs.getattr(ino).expect("live stat").size,
                                new_size,
                                "v{version} journal={journaled} grow={grow} cut={cut}: live success"
                            );
                            if journaled {
                                let sync = ufs.sync();
                                let outcome = match &sync {
                                    Ok(()) => Outcome::New,
                                    Err(UfsError::PostCommit) => {
                                        saw_postcommit += 1;
                                        Outcome::New
                                    }
                                    Err(_) => Outcome::Old,
                                };
                                (outcome, format!("ok sync={sync:?}"))
                            } else {
                                (Outcome::New, "ok".to_string())
                            }
                        }
                        Err(UfsError::PostCommit) => {
                            saw_postcommit += 1;
                            (Outcome::New, format!("postcommit {resize:?}"))
                        }
                        Err(_) => {
                            saw_precommit += 1;
                            assert_eq!(
                                ufs.getattr(ino).expect("live stat").size,
                                old_size,
                                "v{version} journal={journaled} grow={grow} cut={cut}: live EOF"
                            );
                            assert_eq!(
                                read_all(&mut ufs, ino, old_size).expect("live read"),
                                pattern(old_size as usize),
                                "v{version} journal={journaled} grow={grow} cut={cut}: live bytes"
                            );
                            (Outcome::Old, format!("precommit {resize:?}"))
                        }
                    };
                    drop(ufs);
                    let mut check = remount(&data);
                    let size = check.getattr(ino).expect("remount stat").size;
                    let expected = match outcome {
                        Outcome::New => new_size,
                        Outcome::Old => old_size,
                    };
                    assert_eq!(
                        size,
                        expected,
                        "v{version} journal={journaled} grow={grow} cut={cut} total={total} writes={} detail={detail}: on-disk EOF",
                        writes.get().saturating_sub(before)
                    );
                    if outcome == Outcome::New {
                        let bytes = read_all(&mut check, ino, new_size).expect("committed read");
                        let keep = old_size.min(new_size) as usize;
                        assert_eq!(
                            &bytes[..keep],
                            &pattern(old_size as usize)[..keep],
                            "v{version} journal={journaled} grow={grow} cut={cut}: committed prefix"
                        );
                        if grow {
                            assert!(
                                bytes[old_size as usize..].iter().all(|byte| *byte == 0),
                                "v{version} journal={journaled} grow={grow} cut={cut}: grow hole"
                            );
                        }
                    }
                }
            }
        }
    }
    assert!(
        saw_precommit > 0,
        "the matrix never forced a precommit failure"
    );
    assert!(
        saw_postcommit > 0,
        "the journaled matrix never forced a postcommit failure"
    );
}

/// VF-15 indirect edge: shrinking past the direct-block boundary must restore the indirect
/// chain and every data block on a precommit failure.
#[test]
fn a_failed_indirect_shrink_keeps_the_chain_and_bytes() {
    let old_size = 13 * 4096u64;
    let new_size = 4096u64 + 100;
    let (base, ino) = matrix_base(2, false, old_size);
    let total = resize_writes(&base, ino, new_size, false);
    assert!(total > 0, "the indirect resize performed no writes");
    let mut saw_failure = false;
    for cut in 0..=total {
        let data = Rc::new(RefCell::new(base.clone()));
        let disk = CutSharedDisk::new(Rc::clone(&data));
        let writes = Rc::clone(&disk.writes);
        let fail_at = Rc::clone(&disk.fail_at);
        let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).expect("mount");
        let before = writes.get();
        fail_at.set(Some(before.saturating_add(cut)));
        let result = ufs.truncate(ino, new_size);
        if result.is_err() {
            saw_failure = true;
            assert_eq!(
                ufs.getattr(ino).expect("live stat").size,
                old_size,
                "cut {cut}: live indirect shrink EOF"
            );
            assert_eq!(
                read_all(&mut ufs, ino, old_size).expect("live read"),
                pattern(old_size as usize),
                "cut {cut}: live indirect bytes"
            );
        }
        drop(ufs);
        let mut check = remount(&data);
        let size = check.getattr(ino).expect("remount stat").size;
        if result.is_ok() {
            assert_eq!(size, new_size, "cut {cut}: committed indirect EOF");
            let bytes = read_all(&mut check, ino, new_size).expect("committed read");
            assert_eq!(
                bytes,
                pattern(new_size as usize),
                "cut {cut}: committed indirect prefix"
            );
        } else {
            assert_eq!(size, old_size, "cut {cut}: on-disk indirect EOF");
            assert_eq!(
                read_all(&mut check, ino, old_size).expect("on-disk read"),
                pattern(old_size as usize),
                "cut {cut}: on-disk indirect bytes"
            );
        }
    }
    assert!(saw_failure, "the indirect cut range never forced a failure");
}

/// Count the reads a successful shrink performs on a clean mount.
fn shrink_reads(image: &[u8], ino: Ino, size: u64) -> usize {
    let data = Rc::new(RefCell::new(image.to_vec()));
    let disk = CutSharedDisk::new(Rc::clone(&data));
    let reads = Rc::clone(&disk.reads);
    let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).expect("mount");
    let before = reads.get();
    ufs.truncate(ino, size).expect("clean shrink");
    reads.get() - before
}

/// VF-15 prepared-read edge: a read failure before any live mutation must leave the old EOF and
/// bytes, both live and on disk.
#[test]
fn a_read_failure_during_shrink_preparation_keeps_the_old_state() {
    let old_size = 2 * 4096u64;
    let new_size = 4096u64 + 100;
    let (base, ino) = matrix_base(2, false, old_size);
    let total = shrink_reads(&base, ino, new_size);
    assert!(total > 0, "the shrink performed no reads");
    let mut saw_failure = false;
    for cut in 0..=total {
        let data = Rc::new(RefCell::new(base.clone()));
        let disk = CutSharedDisk::new(Rc::clone(&data));
        let reads = Rc::clone(&disk.reads);
        let fail_read_at = Rc::clone(&disk.fail_read_at);
        let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).expect("mount");
        let before = reads.get();
        fail_read_at.set(Some(before.saturating_add(cut)));
        let result = ufs.truncate(ino, new_size);
        if result.is_err() {
            saw_failure = true;
            assert_eq!(
                ufs.getattr(ino).expect("live stat").size,
                old_size,
                "cut {cut}: live read-failure EOF"
            );
            assert_eq!(
                read_all(&mut ufs, ino, old_size).expect("live read"),
                pattern(old_size as usize),
                "cut {cut}: live read-failure bytes"
            );
        }
        drop(ufs);
        let mut check = remount(&data);
        let size = check.getattr(ino).expect("remount stat").size;
        let expected = if result.is_ok() { new_size } else { old_size };
        assert_eq!(size, expected, "cut {cut}: on-disk read-failure EOF");
    }
    assert!(saw_failure, "the read cut range never forced a failure");
}

/// The UFS primary superblock location recorded in `fs_sblockloc`, and the
/// `fs_journallocs[1]` (log block count) field inside it. These are on-disk format constants,
/// not allocator policy. `format` writes the primary at `SBLOCK_UFS1` for both versions.
const SUPERBLOCK_LOCATION_FIELD: usize = 8192;
const SBLOCKLOC_FIELD: usize = 1000;
const JOURNAL_BLOCK_COUNT_FIELD: usize = 880;
const TINY_JOURNAL_SECTORS: u64 = 4;

fn superblock_location(image: &[u8]) -> usize {
    let field = SUPERBLOCK_LOCATION_FIELD + SBLOCKLOC_FIELD;
    u64::from_le_bytes(
        image[field..field + 8]
            .try_into()
            .expect("superblock location field"),
    ) as usize
}

/// Build a journaled image whose recorded log is four 512-byte sectors. The formatter reserves
/// the log area; reduce both the recorded size and the empty headers' circular extent, so the
/// mount uses a valid but tiny WAPBL geometry. The resize's first metadata write then cannot stage
/// the sync summary and must refuse the whole operation before touching the filesystem.
fn tiny_journal_base(old_size: u64) -> (Vec<u8>, Ino) {
    let total = 17 * MIB;
    let opts = matrix_options(total, 2);
    let disk = VecDisk::new(vec![0u8; total as usize]);
    let mut ufs = format_journaled(disk, &opts, MIB).expect("format journaled");
    let file = ufs
        .create(ufs.root(), b"victim", 0o644, 0, 0)
        .expect("create victim");
    ufs.write(file, 0, &pattern(old_size as usize))
        .expect("write");
    ufs.sync().expect("sync");
    let mut image = ufs.unmount().expect("unmount").data;
    let sblockloc = superblock_location(&image);
    let count = sblockloc + JOURNAL_BLOCK_COUNT_FIELD;
    image[count..count + 8].copy_from_slice(&TINY_JOURNAL_SECTORS.to_le_bytes());
    let journal_start = (total - MIB) as usize;
    for slot in [0, 512] {
        let header = journal_start + slot;
        // NetBSD's zero checksum is valid. Keep magic, version, generation,
        // empty pointers and sector shifts; only the declared extent changes.
        image[header + 8..header + 12].fill(0);
        image[header + 72..header + 80]
            .copy_from_slice(&(TINY_JOURNAL_SECTORS * 512 - 1024).to_le_bytes());
    }
    (image, file)
}

/// VF-15 journal-capacity edge: when the log cannot hold the sync summary and its metadata, the
/// resize must return `NoSpace` before publishing, keep the live old EOF/bytes and the free
/// fragment count, and the remount must see the same old state.
#[test]
fn a_full_journal_refuses_the_resize_and_keeps_the_old_state() {
    let old_size = 8192u64;
    let new_size = 4096u64 + 100;
    let (image, ino) = tiny_journal_base(old_size);
    let data = Rc::new(RefCell::new(image));
    let disk = CutSharedDisk::new(Rc::clone(&data));
    let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).expect("mount");
    let before = ufs.statfs();
    let result = ufs.truncate(ino, new_size);
    assert_eq!(
        result,
        Err(UfsError::NoSpace),
        "a full journal must refuse the resize"
    );
    assert_eq!(
        ufs.getattr(ino).expect("live stat").size,
        old_size,
        "a refused resize changed the live EOF"
    );
    assert_eq!(
        read_all(&mut ufs, ino, old_size).expect("live read"),
        pattern(old_size as usize),
        "a refused resize changed the live bytes"
    );
    let after = ufs.statfs();
    assert_eq!(
        after.blocks_free, before.blocks_free,
        "a refused resize changed the free-fragment bitmap"
    );
    assert_eq!(
        after.files_free, before.files_free,
        "a refused resize changed the free-inode bitmap"
    );
    drop(ufs);
    let mut check = remount(&data);
    assert_eq!(
        check.getattr(ino).expect("remount stat").size,
        old_size,
        "the remount saw the refused resize"
    );
    assert_eq!(
        read_all(&mut check, ino, old_size).expect("remount read"),
        pattern(old_size as usize),
        "the remount saw changed bytes"
    );
    assert_eq!(
        check.statfs().blocks_free,
        before.blocks_free,
        "the remount saw a changed free-fragment bitmap"
    );
}
