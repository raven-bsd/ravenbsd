// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Durable orphan tracking and interruption of mount-time logical cleanup.

use super::*;
use crate::check::{Mode, check};
use crate::mkfs::{MkfsOptions, format_journaled};
use crate::{MountOptions, Ufs};
use std::cell::RefCell;
use std::rc::Rc;

const MIB: u64 = 1024 * 1024;
const LOG_START: u64 = 16 * MIB;

#[derive(Default)]
struct State {
    bytes: Vec<u8>,
    durable: Vec<u8>,
    writes: usize,
    flushes: usize,
    fail_write: Option<usize>,
    fail_flush: Option<usize>,
    fail_home_after_commit: bool,
    fail_after_reset: bool,
    committed: bool,
    reset: bool,
}

#[derive(Clone)]
struct Disk(Rc<RefCell<State>>);

impl Disk {
    fn new(bytes: Vec<u8>) -> Self {
        Self(Rc::new(RefCell::new(State {
            durable: bytes.clone(),
            bytes,
            ..State::default()
        })))
    }

    fn bytes(&self) -> Vec<u8> {
        self.0.borrow().bytes.clone()
    }
}

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.0.borrow().bytes.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let state = self.0.borrow();
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        buf.copy_from_slice(state.bytes.get(start..end).ok_or(IoError)?);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        if state.fail_write == Some(state.writes)
            || (state.fail_after_reset && state.reset)
            || (state.fail_home_after_commit && state.committed && offset < LOG_START)
        {
            return Err(IoError);
        }
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        state
            .bytes
            .get_mut(start..end)
            .ok_or(IoError)?
            .copy_from_slice(buf);
        state.writes += 1;
        if (offset == LOG_START || offset == LOG_START + DEV_BSIZE)
            && let Some(header) = parse_header(buf, 512).map_err(|_| IoError)?
        {
            if header.head != 0 {
                state.committed = true;
            } else if state.committed {
                state.reset = true;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        if state.fail_flush == Some(state.flushes) || (state.fail_after_reset && state.reset) {
            return Err(IoError);
        }
        state.flushes += 1;
        state.durable = state.bytes.clone();
        Ok(())
    }
}

fn fixture(version: u8) -> (Ufs<Disk>, Disk, crate::types::StatFs) {
    let disk = Disk::new(vec![0; (17 * MIB) as usize]);
    let opts = MkfsOptions {
        size: 17 * MIB,
        version,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "orphan-recovery",
        timestamp: 1_767_225_600,
    };
    let mut ufs = format_journaled(disk.clone(), &opts, MIB).unwrap();
    let root = ufs.root();
    let keeper = ufs.create(root, b"keeper", 0o644, 0, 0).unwrap();
    ufs.write(keeper, 0, b"must survive orphan recovery")
        .unwrap();
    ufs.sync().unwrap();
    let baseline = ufs.statfs();
    (ufs, disk, baseline)
}

fn orphan(ufs: &mut Ufs<Disk>, kind: u8) -> Ino {
    let root = ufs.root();
    let ino = match kind {
        0 => {
            let ino = ufs.create(root, b"victim", 0o644, 0, 0).unwrap();
            ufs.write(ino, 0, &[0x71; 8193]).unwrap();
            ino
        }
        1 => ufs.symlink(root, b"victim", b"keeper", 0, 0).unwrap(),
        2 => ufs.symlink(root, b"victim", &[b'x'; 256], 0, 0).unwrap(),
        3 => ufs.mkdir(root, b"victim", 0o755, 0, 0).unwrap(),
        _ => unreachable!(),
    };
    ufs.sync().unwrap();
    if kind == 3 {
        ufs.rmdir(root, b"victim").unwrap();
    } else {
        ufs.unlink(root, b"victim").unwrap();
    }
    assert_eq!(ufs.getattr(ino).unwrap().nlink, 0);
    ino
}

fn recovered(disk: Disk, baseline: crate::types::StatFs) {
    let mut ufs = Ufs::mount(disk.clone(), MountOptions { read_only: false }).unwrap();
    let root = ufs.root();
    assert_eq!(ufs.lookup(root, b"victim"), Err(UfsError::NotFound));
    let keeper = ufs.lookup(root, b"keeper").unwrap();
    let mut bytes = [0; 28];
    assert_eq!(ufs.read(keeper, 0, &mut bytes).unwrap(), bytes.len());
    assert_eq!(&bytes, b"must survive orphan recovery");
    ufs.verify_allocation().unwrap();
    assert_eq!(
        ufs.statfs().files_free,
        baseline.files_free,
        "orphan inode leaked"
    );
    assert_eq!(
        ufs.statfs().blocks_free,
        baseline.blocks_free,
        "orphan blocks leaked"
    );
    ufs.unmount().unwrap();
    let report = check(&mut disk.clone(), Mode::ReadOnly).unwrap();
    assert!(report.clean_after, "{:?}", report.findings);
}

fn committed_orphan(version: u8, kind: u8) -> (Vec<u8>, crate::types::StatFs) {
    let (mut ufs, disk, baseline) = fixture(version);
    orphan(&mut ufs, kind);
    {
        let mut state = disk.0.borrow_mut();
        state.committed = false;
        state.fail_home_after_commit = true;
    }
    assert_eq!(ufs.sync(), Err(UfsError::PostCommit));
    assert!(
        ufs.journal
            .as_ref()
            .unwrap()
            .is_dirty(&mut disk.clone())
            .unwrap()
    );
    (disk.bytes(), baseline)
}

#[test]
fn checkpoint_keeps_zero_link_inodes_recoverable_without_destroying_live_references() {
    for version in [1, 2] {
        let (mut ufs, disk, baseline) = fixture(version);
        let ino = orphan(&mut ufs, 0);
        ufs.sync().unwrap();
        let mut buf = [0; 1];
        assert_eq!(ufs.read(ino, 0, &mut buf).unwrap(), 1);
        assert_eq!(
            buf,
            [0x71],
            "sync must not free a still-open unlinked inode"
        );
        drop(ufs);
        recovered(disk, baseline);
    }
}

#[test]
fn replay_cleans_regular_fast_slow_link_and_directory_zero_link_inodes() {
    for version in [1, 2] {
        for kind in 0..4 {
            let (bytes, baseline) = committed_orphan(version, kind);
            recovered(Disk::new(bytes), baseline);
        }
    }
}

#[test]
fn interruption_after_log_reset_cannot_erase_pending_inode_cleanup() {
    for version in [1, 2] {
        let (bytes, baseline) = committed_orphan(version, 0);
        let disk = Disk::new(bytes);
        {
            let mut state = disk.0.borrow_mut();
            state.committed = true;
            state.fail_after_reset = true;
        }
        assert!(Ufs::mount(disk.clone(), MountOptions { read_only: false }).is_err());
        assert!(
            disk.0.borrow().reset,
            "the interruption hook never reached a log reset"
        );
        recovered(Disk::new(disk.bytes()), baseline);
    }
}

#[test]
fn every_recovery_write_and_flush_prefix_is_retryable_from_a_fresh_mount() {
    for version in [1, 2] {
        let (bytes, baseline) = committed_orphan(version, 0);
        let probe = Disk::new(bytes.clone());
        recovered(probe.clone(), baseline);
        let writes = probe.0.borrow().writes;
        let flushes = probe.0.borrow().flushes;
        assert!(writes > 0 && writes < 4096 && flushes > 0 && flushes < 128);
        for lose_unflushed in [false, true] {
            for (write, count) in [(true, writes), (false, flushes)] {
                for cut in 0..=count {
                    let disk = Disk::new(bytes.clone());
                    if write {
                        disk.0.borrow_mut().fail_write = Some(cut);
                    } else {
                        disk.0.borrow_mut().fail_flush = Some(cut);
                    }
                    let attempt = Ufs::mount(disk.clone(), MountOptions { read_only: false });
                    drop(attempt);
                    let image = if lose_unflushed {
                        disk.0.borrow().durable.clone()
                    } else {
                        disk.bytes()
                    };
                    recovered(Disk::new(image), baseline);
                }
            }
        }
        std::eprintln!(
            "UFS{version} orphan recovery: {writes} write cuts, {flushes} flush cuts; both all-written-persist and lose-unflushed models passed"
        );
    }
}

#[test]
fn orphan_snapshots_survive_later_commits_wraparound_and_discard() {
    let (mut ufs, disk, baseline) = fixture(2);
    format_log(&mut disk.clone(), LOG_START, 64 * 1024 + CIRC_OFFSET, 512).unwrap();
    ufs.journal.as_mut().unwrap().circ_size = 64 * 1024;
    let ino = orphan(&mut ufs, 0);
    ufs.sync().unwrap();
    let mut previous = ufs.journal.as_ref().unwrap().head;
    let mut wraps = 0;
    for _ in 0..96 {
        ufs.sync().unwrap();
        let journal = ufs.journal.as_ref().unwrap();
        assert!(journal.inodes.contains_key(&ino));
        if journal.head < previous {
            wraps += 1;
        }
        previous = journal.head;
    }
    assert!(wraps > 0, "test never wrapped the retained inode ring");
    assert!(matches!(
        ufs.disable_journal(),
        Err(UfsError::Unsupported(_))
    ));
    assert!(ufs.is_journaled());
    let journal = ufs.journal.as_mut().unwrap();
    journal.forget_inode(ino);
    journal.note_inode(4000, 0o100644);
    journal.discard();
    assert_eq!(journal.inodes, journal.committed_inodes);
    assert!(journal.inodes.contains_key(&ino));
    drop(ufs);
    recovered(disk, baseline);
}

#[test]
fn new_transactions_reserve_the_previous_and_replacement_inode_lists() {
    let (mut ufs, disk, _) = fixture(2);
    format_log(&mut disk.clone(), LOG_START, 64 * 1024 + CIRC_OFFSET, 512).unwrap();
    let journal = ufs.journal.as_mut().unwrap();
    journal.circ_size = 64 * 1024;
    for ino in 100..164 {
        journal.note_inode(ino, 0o100644);
    }
    journal.commit(&mut disk.clone()).unwrap();
    for ino in 101..164 {
        journal.forget_inode(ino);
    }
    journal.stage(4096, &[0x73; 31744]);
    journal.stage(131072, &[0x73; 31744]);
    assert_eq!(journal.used_bytes(), 1024);
    assert!(!journal.has_room_full(&[]));
    let before = disk.bytes();
    let writes = disk.0.borrow().writes;
    assert_eq!(journal.commit(&mut disk.clone()), Err(UfsError::NoSpace));
    assert_eq!(disk.0.borrow().writes, writes);
    assert!(disk.bytes() == before, "capacity refusal changed the disk");
    // At this boundary the transaction and old list fit exactly, but the
    // replacement checkpoint still needs another sector. Neither reservation
    // may be omitted, even when the new orphan list shrinks from two sectors.
    journal.stage(131072, &[0x73; 31232]);
    assert_eq!(
        journal.encoded_layout(&[]).unwrap().0 + journal.used_bytes(),
        journal.circ_size
    );
    assert!(!journal.has_room_full(&[]));
    assert_eq!(journal.commit(&mut disk.clone()), Err(UfsError::NoSpace));
    assert_eq!(disk.0.borrow().writes, writes);
    assert!(
        disk.bytes() == before,
        "checkpoint reservation changed the disk"
    );
}

#[test]
fn replay_handles_mode_zero_directory_and_already_freed_inode_idempotently() {
    for version in [1, 2] {
        for already_free in [false, true] {
            let (mut ufs, disk, baseline) = fixture(version);
            let root = ufs.root();
            let ino = ufs.alloc_inode(root, 0o040755).unwrap();
            if already_free {
                ufs.free_inode(ino, 0o040755).unwrap();
            } else {
                let mut inode = ufs.load_inode(ino).unwrap();
                inode.mode = 0;
                ufs.store_inode(ino, &inode).unwrap();
            }
            ufs.journal.as_mut().unwrap().note_inode(ino, 0o040755);
            {
                let mut state = disk.0.borrow_mut();
                state.committed = false;
                state.fail_home_after_commit = true;
            }
            assert_eq!(ufs.sync(), Err(UfsError::PostCommit));
            recovered(Disk::new(disk.bytes()), baseline);
        }
    }
}

#[test]
fn recovery_policy_uses_the_same_journaled_inode_cleanup_as_mount() {
    for version in [1, 2] {
        let (bytes, baseline) = committed_orphan(version, 0);
        let mut disk = Disk::new(bytes);
        let result = crate::check::recover(&mut disk, false).unwrap();
        assert!(matches!(
            result,
            crate::check::Recovery::Replayed { repaired: 0 }
        ));
        recovered(disk, baseline);
    }
}

#[test]
fn offline_repair_completes_journal_cleanup_before_editing_inode_links() {
    let (mut ufs, disk, baseline) = fixture(2);
    orphan(&mut ufs, 0);
    ufs.sync().unwrap();
    drop(ufs);
    let report = check(&mut disk.clone(), Mode::Repair).unwrap();
    assert!(report.clean_after, "{:?}", report.findings);
    recovered(disk, baseline);
}

#[test]
fn interrupted_offline_repair_keeps_the_orphan_obligation_recoverable() {
    let (mut ufs, disk, baseline) = fixture(2);
    orphan(&mut ufs, 0);
    ufs.sync().unwrap();
    drop(ufs);
    let image = disk.bytes();
    let probe = Disk::new(image.clone());
    check(&mut probe.clone(), Mode::Repair).unwrap();
    let writes = probe.0.borrow().writes;
    assert!(writes > 0 && writes < 4096);
    for cut in 0..=writes {
        let attempt = Disk::new(image.clone());
        attempt.0.borrow_mut().fail_write = Some(cut);
        let _ = check(&mut attempt.clone(), Mode::Repair);
        recovered(Disk::new(attempt.bytes()), baseline);
    }
}

#[test]
fn cleanup_never_frees_a_linked_inode_or_the_root_from_an_inode_record() {
    for target_root in [false, true] {
        let (mut ufs, disk, _) = fixture(2);
        let root = ufs.root();
        let ino = if target_root {
            root
        } else {
            ufs.lookup(root, b"keeper").unwrap()
        };
        let (fsba, slot) = ufs.fs.ino_to_fsba(ino).unwrap();
        let offset = ufs.fs.frag_offset(fsba).unwrap() as usize + slot * ufs.fs.inode_size();
        let len = ufs.fs.inode_size();
        ufs.journal.as_mut().unwrap().note_inode(ino, 0o100644);
        ufs.sync().unwrap();
        let before = disk.bytes()[offset..offset + len].to_vec();
        drop(ufs);
        assert!(matches!(
            Ufs::mount(disk.clone(), MountOptions { read_only: false }),
            Err(UfsError::Corrupt(_))
        ));
        assert_eq!(&disk.bytes()[offset..offset + len], before);
    }
}
