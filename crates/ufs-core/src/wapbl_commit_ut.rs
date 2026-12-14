// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Commit capacity, uncertain completion and generation-rollover controls.

use super::*;

struct Disk {
    bytes: Vec<u8>,
    writes: usize,
    flushes: usize,
    write_error_at: Option<usize>,
    write_error_offset: Option<u64>,
    write_before_error: bool,
    flush_error_at: Option<usize>,
}

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        buf.copy_from_slice(self.bytes.get(start..end).ok_or(IoError)?);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<(), IoError> {
        let fail =
            self.write_error_at == Some(self.writes) || self.write_error_offset == Some(offset);
        if fail && !self.write_before_error {
            return Err(IoError);
        }
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(data.len()).ok_or(IoError)?;
        self.bytes
            .get_mut(start..end)
            .ok_or(IoError)?
            .copy_from_slice(data);
        self.writes += 1;
        if fail { Err(IoError) } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<(), IoError> {
        let fail = self.flush_error_at == Some(self.flushes);
        self.flushes += 1;
        if fail { Err(IoError) } else { Ok(()) }
    }
}

fn fixture(circ_size: u64) -> (Disk, Journal) {
    let mut disk = Disk {
        bytes: vec![0; 2 * 1024 * 1024],
        writes: 0,
        flushes: 0,
        write_error_at: None,
        write_error_offset: None,
        write_before_error: false,
        flush_error_at: None,
    };
    format_log(&mut disk, 1024 * 1024, circ_size + CIRC_OFFSET, 512).unwrap();
    let mut journal = Journal {
        start: 1024 * 1024,
        block_size: 512,
        circ_off: CIRC_OFFSET,
        circ_size,
        head: 0,
        tail: 0,
        generation: 0,
        active: false,
        pending: BTreeMap::new(),
        inodes: BTreeMap::new(),
        committed_inodes: BTreeMap::new(),
        checkpointed: false,
    };
    journal.start(&mut disk).unwrap();
    disk.writes = 0;
    disk.flushes = 0;
    (disk, journal)
}

fn many_blocks(journal: &mut Journal) {
    for sector in 0..256 {
        assert!(journal.stage(4096 + sector * DEV_BSIZE, &[0x11; LOG_BLOCK]));
    }
}

fn many_inodes(journal: &mut Journal) {
    for ino in 2..1002 {
        journal.note_inode(ino, 0o100644);
    }
}

#[test]
fn capacity_accounts_for_every_block_record_header() {
    let (_, mut journal) = fixture(256 * DEV_BSIZE + 3072);
    many_blocks(&mut journal);
    assert!(!journal.has_room_full(&[]));
}

#[test]
fn capacity_accounts_for_every_inode_record_header() {
    let (_, mut journal) = fixture(8192);
    many_inodes(&mut journal);
    assert!(!journal.has_room_full(&[]));
}

#[test]
fn oversized_commit_is_refused_before_any_log_or_home_write() {
    for inodes_only in [false, true] {
        let (mut disk, mut journal) = fixture(if inodes_only {
            8192
        } else {
            256 * DEV_BSIZE + 3072
        });
        if inodes_only {
            many_inodes(&mut journal);
        } else {
            many_blocks(&mut journal);
        }
        let before = disk.bytes.clone();
        assert_eq!(journal.commit(&mut disk), Err(UfsError::NoSpace));
        assert_eq!(disk.bytes, before);
        assert_eq!(disk.writes, 0);
    }
}

#[test]
fn failed_commit_header_flush_is_not_safe_to_roll_back() {
    let (mut disk, mut journal) = fixture(1024 * 1024 - CIRC_OFFSET);
    journal.stage(4096, &[0x11; LOG_BLOCK]);
    disk.flush_error_at = Some(1); // Records flush succeeds; commit-header flush fails.
    assert_eq!(journal.commit(&mut disk), Err(UfsError::CommitUncertain));
    assert!(journal.is_dirty(&mut disk).unwrap());
    assert_eq!(&disk.bytes[4096..4608], &[0; LOG_BLOCK]);
}

#[test]
fn commit_header_write_with_uncertain_completion_is_not_safe_to_roll_back() {
    let (mut disk, mut journal) = fixture(1024 * 1024 - CIRC_OFFSET);
    journal.stage(4096, &[0x11; LOG_BLOCK]);
    disk.write_error_at = Some(2); // Record header, data, then commit header.
    disk.write_before_error = true; // Device persisted it but reports an error.
    assert_eq!(journal.commit(&mut disk), Err(UfsError::CommitUncertain));
    assert!(journal.is_dirty(&mut disk).unwrap());
}

#[test]
fn generation_rollover_keeps_a_committed_checkpoint_failure_replayable() {
    let (mut disk, mut journal) = fixture(1024 * 1024 - CIRC_OFFSET);
    for generation in [u32::MAX - 1, u32::MAX] {
        let mut header = journal.make_header(0, 0);
        header.generation = generation;
        journal.write_header(&mut disk, &header).unwrap();
    }
    journal.start(&mut disk).unwrap();
    journal.stage(4096, &[0x3c; LOG_BLOCK]);
    disk.writes = 0;
    disk.write_error_offset = Some(4096); // Checkpoint, after all rollover header writes/flushes.
    assert_eq!(journal.commit(&mut disk), Err(UfsError::PostCommit));
    assert!(journal.is_dirty(&mut disk).unwrap());
    disk.write_error_offset = None;
    journal.replay(&mut disk, 1024 * 1024).unwrap();
    assert_eq!(&disk.bytes[4096..4608], &[0x3c; LOG_BLOCK]);
}

#[test]
fn a_fitting_transaction_still_commits_and_replays_cleanly() {
    let (mut disk, mut journal) = fixture(8192);
    journal.stage(4096, &[0x5a; LOG_BLOCK]);
    assert!(journal.has_room_full(&[]));
    journal.commit(&mut disk).unwrap();
    assert_eq!(&disk.bytes[4096..4608], &[0x5a; LOG_BLOCK]);
    assert!(!journal.is_dirty(&mut disk).unwrap());
}

#[test]
fn precommit_record_flush_failure_remains_io() {
    let (mut disk, mut journal) = fixture(8192);
    journal.stage(4096, &[0x11; LOG_BLOCK]);
    disk.flush_error_at = Some(0);
    assert_eq!(journal.commit(&mut disk), Err(UfsError::Io));
    assert!(!journal.is_dirty(&mut disk).unwrap());
    assert_eq!(&disk.bytes[4096..4608], &[0; LOG_BLOCK]);
}

#[test]
fn each_uncertain_rollover_header_cut_leaves_only_the_old_or_committed_state() {
    for cut in [2, 3] {
        for persist in [false, true] {
            let (mut disk, mut journal) = fixture(8192);
            for generation in [u32::MAX - 1, u32::MAX] {
                let mut header = journal.make_header(0, 0);
                header.generation = generation;
                journal.write_header(&mut disk, &header).unwrap();
            }
            journal.start(&mut disk).unwrap();
            journal.stage(4096, &[0x11; LOG_BLOCK]);
            disk.writes = 0;
            disk.write_error_at = Some(cut);
            disk.write_before_error = persist;
            assert_eq!(journal.commit(&mut disk), Err(UfsError::CommitUncertain));
            assert_eq!(&disk.bytes[4096..4608], &[0; LOG_BLOCK]);
            let committed = journal.is_dirty(&mut disk).unwrap();
            disk.write_error_at = None;
            journal.replay(&mut disk, 1024 * 1024).unwrap();
            assert_eq!(
                &disk.bytes[4096..4608],
                &[if committed { 0x11 } else { 0 }; LOG_BLOCK]
            );
            assert!(!journal.is_dirty(&mut disk).unwrap());
        }
    }
}

#[test]
fn every_rollover_reset_header_cut_preserves_the_committed_contents() {
    for cut in [4, 5] {
        for persist in [false, true] {
            let (mut disk, mut journal) = fixture(8192);
            let mut header = journal.make_header(0, 0);
            header.generation = u32::MAX - 1;
            journal.write_header(&mut disk, &header).unwrap();
            journal.start(&mut disk).unwrap();
            journal.stage(4096, &[0x22; LOG_BLOCK]);
            disk.writes = 0;
            disk.write_error_at = Some(cut);
            disk.write_before_error = persist;
            assert_eq!(journal.commit(&mut disk), Err(UfsError::PostCommit));
            disk.write_error_at = None;
            journal.replay(&mut disk, 1024 * 1024).unwrap();
            assert_eq!(&disk.bytes[4096..4608], &[0x22; LOG_BLOCK]);
            assert!(!journal.is_dirty(&mut disk).unwrap());
            journal.start(&mut disk).unwrap();
            journal.stage(4096, &[0x33; LOG_BLOCK]);
            journal.commit(&mut disk).unwrap();
            assert_eq!(&disk.bytes[4096..4608], &[0x33; LOG_BLOCK]);
        }
    }
}

#[test]
fn prospective_capacity_replaces_offsets_instead_of_double_counting() {
    let (_, mut journal) = fixture(8192);
    journal.stage(4096, &[0; 1024]);
    assert_eq!(
        journal
            .encoded_layout(&[(4096, 512), (4096, 1536)])
            .unwrap()
            .0,
        2048
    );
    assert_eq!(journal.encoded_layout(&[(8192, 512)]).unwrap().0, 2048);
    assert!(journal.encoded_layout(&[(4096, usize::MAX)]).is_err());
    assert!(journal.encoded_layout(&[(u64::MAX - 511, 512)]).is_err());
}

#[test]
fn an_uncertain_filesystem_commit_blocks_every_followup_mutation_and_sync() {
    use crate::mkfs::{MkfsOptions, format_journaled};
    use crate::{MountOptions, Ufs};
    let mut disk = fixture(8192).0;
    disk.bytes.resize(17 * 1024 * 1024, 0);
    let opts = MkfsOptions {
        size: 17 * 1024 * 1024,
        version: 2,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "commit-errors",
        timestamp: 1_767_225_600,
    };
    let mut ufs = format_journaled(disk, &opts, 1024 * 1024).unwrap();
    let file = ufs.create(ufs.root(), b"stable", 0o644, 0, 0).unwrap();
    ufs.write(file, 0, b"durable baseline").unwrap();
    ufs.sync().unwrap();
    ufs.disk.flush_error_at = Some(ufs.disk.flushes + 1);
    assert_eq!(ufs.sync(), Err(UfsError::CommitUncertain));
    let before = ufs.disk.bytes.clone();
    let writes = ufs.disk.writes;
    assert_eq!(
        ufs.write(file, 0, b"not allowed"),
        Err(UfsError::CommitUncertain)
    );
    assert_eq!(ufs.truncate(file, 0), Err(UfsError::CommitUncertain));
    assert_eq!(ufs.fallocate(file, 0, 8192), Err(UfsError::CommitUncertain));
    assert_eq!(ufs.sync(), Err(UfsError::CommitUncertain));
    assert_eq!(ufs.fsync(file), Err(UfsError::CommitUncertain));
    assert_eq!(ufs.disable_journal(), Err(UfsError::CommitUncertain));
    assert_eq!(ufs.enable_journal(), Err(UfsError::CommitUncertain));
    assert_eq!(ufs.disk.writes, writes);
    assert_eq!(ufs.disk.bytes, before);
    let mut disk = ufs.into_inner();
    disk.flush_error_at = None;
    let mut recovered = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
    let mut buf = [0; 16];
    assert_eq!(recovered.read(file, 0, &mut buf).unwrap(), 16);
    assert_eq!(&buf, b"durable baseline");
    recovered.verify_allocation().unwrap();
}
