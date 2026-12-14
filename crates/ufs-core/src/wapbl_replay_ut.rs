// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fail-closed journal replay controls over an in-memory device, never host disks.

use super::*;

struct Disk {
    bytes: Vec<u8>,
    read_error: bool,
    read_failure_offset: Option<u64>,
    write_failure_after: Option<usize>,
    writes: usize,
}

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        if self.read_error || self.read_failure_offset == Some(offset) {
            return Err(IoError);
        }
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        buf.copy_from_slice(self.bytes.get(start..end).ok_or(IoError)?);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<(), IoError> {
        if self
            .write_failure_after
            .is_some_and(|limit| self.writes >= limit)
        {
            return Err(IoError);
        }
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(data.len()).ok_or(IoError)?;
        self.bytes
            .get_mut(start..end)
            .ok_or(IoError)?
            .copy_from_slice(data);
        self.writes += 1;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn fixture() -> (Disk, Journal) {
    let mut disk = Disk {
        bytes: vec![0; 2 * 1024 * 1024],
        read_error: false,
        read_failure_offset: None,
        write_failure_after: None,
        writes: 0,
    };
    format_log(&mut disk, 1024 * 1024, 1024 * 1024, 512).expect("format");
    let journal = Journal {
        start: 1024 * 1024,
        block_size: 512,
        circ_off: CIRC_OFFSET,
        circ_size: 1024 * 1024 - CIRC_OFFSET,
        head: 0,
        tail: 0,
        generation: 1,
        active: true,
        pending: BTreeMap::new(),
        inodes: BTreeMap::new(),
        committed_inodes: BTreeMap::new(),
        checkpointed: false,
    };
    disk.writes = 0;
    (disk, journal)
}

fn commit_record(disk: &mut Disk, journal: &mut Journal) {
    assert!(journal.stage(4096, &[0x7b; 512]));
    let mut off = journal.circ_off;
    journal
        .write_block_records(disk, &mut off)
        .expect("records");
    journal.generation = 2;
    journal
        .write_header(disk, &journal.make_header(off, 0))
        .expect("commit");
}

#[test]
fn replay_propagates_header_read_errors_without_writes() {
    let (mut disk, mut journal) = fixture();
    disk.read_error = true;
    assert_eq!(journal.replay(&mut disk, 1024 * 1024), Err(UfsError::Io));
    assert_eq!(disk.writes, 0);
}

#[test]
fn start_does_not_format_an_unreadable_existing_log() {
    let (mut disk, mut journal) = fixture();
    disk.read_error = true;
    assert_eq!(journal.start(&mut disk), Err(UfsError::Io));
    assert_eq!(disk.writes, 0);
}

#[test]
fn replay_refuses_two_unrecognized_headers_without_writes() {
    let (mut disk, mut journal) = fixture();
    disk.bytes[journal.start as usize..journal.start as usize + 1024].fill(0);
    let before = disk.bytes.clone();
    assert!(matches!(
        journal.replay(&mut disk, 1024 * 1024),
        Err(UfsError::Corrupt(_))
    ));
    assert_eq!(disk.bytes, before);
}

#[test]
fn replay_refuses_invalid_empty_header_geometry_without_writes() {
    let (mut disk, mut journal) = fixture();
    let mut header = journal.make_header(0, 0);
    header.circ_off = 0;
    journal.generation = 2;
    header.generation = 2;
    journal.write_header(&mut disk, &header).expect("header");
    let before = disk.bytes.clone();
    assert!(matches!(
        journal.replay(&mut disk, 1024 * 1024),
        Err(UfsError::Corrupt(_))
    ));
    assert_eq!(disk.bytes, before);
}

#[test]
fn replay_refuses_a_record_crossing_the_committed_head_without_writes() {
    let (mut disk, mut journal) = fixture();
    commit_record(&mut disk, &mut journal);
    journal.generation = 3;
    journal
        .write_header(&mut disk, &journal.make_header(journal.circ_off + 512, 0))
        .expect("short head");
    let before = disk.bytes.clone();
    assert!(matches!(
        journal.replay(&mut disk, 1024 * 1024),
        Err(UfsError::Corrupt(_))
    ));
    assert_eq!(disk.bytes, before);
}

#[test]
fn replay_rejects_an_overflowing_home_extent_without_panicking() {
    let (mut disk, mut journal) = fixture();
    commit_record(&mut disk, &mut journal);
    let pointer = (journal.start + journal.circ_off + 16) as usize;
    disk.bytes[pointer..pointer + 8].copy_from_slice(&(u64::MAX / 512).to_le_bytes());
    let before = disk.bytes.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        journal.replay(&mut disk, 1024 * 1024)
    }));
    assert!(matches!(result, Ok(Err(UfsError::Corrupt(_)))));
    assert_eq!(disk.bytes, before);
}

#[test]
fn replay_rejects_an_unaligned_head_without_writes() {
    let (mut disk, mut journal) = fixture();
    commit_record(&mut disk, &mut journal);
    journal.generation = 3;
    journal
        .write_header(&mut disk, &journal.make_header(journal.circ_off + 513, 0))
        .expect("head");
    let before = disk.bytes.clone();
    assert!(matches!(journal.open(&mut disk), Err(UfsError::Corrupt(_))));
    assert_eq!(disk.bytes, before);
}

fn append_extent(
    disk: &mut Disk,
    journal: &Journal,
    off: &mut u64,
    kind: u32,
    home: u64,
    data: &[u8],
) {
    let mut raw = [0; LOG_BLOCK];
    write_u32(&mut raw, 0, kind).unwrap();
    let len = LOG_BLOCK
        + if kind == WAPBL_WC_BLOCKS {
            data.len()
        } else {
            0
        };
    write_i32(&mut raw, 4, len as i32).unwrap();
    write_i32(&mut raw, 8, 1).unwrap();
    write_u64(&mut raw, 16, home / DEV_BSIZE).unwrap();
    write_i32(&mut raw, 28, data.len() as i32).unwrap();
    journal.circ_write(disk, *off, &raw).unwrap();
    *off = circ_advance(*off, LOG_BLOCK as u64, journal.circ_off, journal.circ_size).unwrap();
    if kind == WAPBL_WC_BLOCKS {
        journal.circ_write(disk, *off, data).unwrap();
        *off = circ_advance(*off, data.len() as u64, journal.circ_off, journal.circ_size).unwrap();
    }
}

fn seal(disk: &mut Disk, journal: &mut Journal, head: u64, tail: u64) {
    journal.generation += 1;
    journal
        .write_header(disk, &journal.make_header(head, tail))
        .unwrap();
}

#[test]
fn replay_overlapping_extents_follow_log_order_per_sector() {
    // Both address orderings; BTreeMap iteration order must not decide recency.
    for (old, new, old_len, new_len) in [
        (4096, 4608, 1536, 512),
        (4608, 4096, 512, 1536),
        (4096, 4096, 1536, 512),
    ] {
        let (mut disk, mut journal) = fixture();
        let mut off = journal.circ_off;
        append_extent(
            &mut disk,
            &journal,
            &mut off,
            WAPBL_WC_BLOCKS,
            old,
            &vec![0x11; old_len],
        );
        append_extent(
            &mut disk,
            &journal,
            &mut off,
            WAPBL_WC_BLOCKS,
            new,
            &vec![0x22; new_len],
        );
        seal(&mut disk, &mut journal, off, CIRC_OFFSET);
        journal.replay(&mut disk, 1024 * 1024).unwrap();
        let mut expected = vec![0; 2048];
        expected[old as usize - 4096..old as usize - 4096 + old_len].fill(0x11);
        expected[new as usize - 4096..new as usize - 4096 + new_len].fill(0x22);
        assert_eq!(&disk.bytes[4096..6144], expected, "old={old} new={new}");
    }
}

#[test]
fn replay_partial_revocation_preserves_only_unrevoked_sectors() {
    for revoke in [4096, 4608, 5120] {
        let (mut disk, mut journal) = fixture();
        disk.bytes[4096..5632].fill(0x5a);
        let mut off = journal.circ_off;
        append_extent(
            &mut disk,
            &journal,
            &mut off,
            WAPBL_WC_BLOCKS,
            4096,
            &[0x11; 1536],
        );
        append_extent(
            &mut disk,
            &journal,
            &mut off,
            WAPBL_WC_REVOCATIONS,
            revoke,
            &[0; 512],
        );
        seal(&mut disk, &mut journal, off, CIRC_OFFSET);
        journal.replay(&mut disk, 1024 * 1024).unwrap();
        let mut expected = [0x11; 1536];
        expected[revoke as usize - 4096..revoke as usize - 4096 + 512].fill(0x5a);
        assert_eq!(&disk.bytes[4096..5632], expected, "revoke={revoke}");
    }
}

#[test]
fn dirty_detection_validates_empty_geometry() {
    let (mut disk, journal) = fixture();
    let mut header = journal.make_header(0, 0);
    header.fs_bshift = 63;
    header.generation = 2;
    journal.write_header(&mut disk, &header).unwrap();
    assert!(matches!(
        journal.is_dirty(&mut disk),
        Err(UfsError::Corrupt(_))
    ));
}

#[test]
fn start_refuses_missing_headers_instead_of_formatting() {
    let (mut disk, mut journal) = fixture();
    disk.bytes[journal.start as usize..journal.start as usize + 1024].fill(0);
    let before = disk.bytes.clone();
    assert!(matches!(
        journal.start(&mut disk),
        Err(UfsError::Corrupt(_))
    ));
    assert_eq!(disk.bytes, before);
}

#[test]
fn each_header_read_error_is_propagated() {
    for slot in [0, DEV_BSIZE] {
        let (mut disk, mut journal) = fixture();
        disk.read_failure_offset = Some(journal.start + slot);
        assert_eq!(journal.replay(&mut disk, 1024 * 1024), Err(UfsError::Io));
        assert_eq!(disk.writes, 0);
    }
}

#[test]
fn malformed_committed_records_are_refused_without_home_or_header_writes() {
    // Mutate one field of a known committed transaction. No fixture is on a
    // physical device; even the overflowing address only reaches this Vec.
    for (field, value) in [
        (0, 0),
        (4, 0),
        (4, (-512i32) as u32),
        (4, 1536),
        (8, (-1i32) as u32),
        (8, 32),
        (8, 0),
        (28, 0),
        (28, (-512i32) as u32),
        (28, 513),
        (28, 1024),
        (0, WAPBL_WC_REVOCATIONS),
        (0, WAPBL_WC_INODES),
    ] {
        let (mut disk, mut journal) = fixture();
        commit_record(&mut disk, &mut journal);
        let at = (journal.start + journal.circ_off) as usize + field;
        disk.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        let before = disk.bytes.clone();
        disk.writes = 0;
        assert!(
            matches!(
                journal.replay(&mut disk, 1024 * 1024),
                Err(UfsError::Corrupt(_))
            ),
            "field={field} value={value}"
        );
        assert_eq!(disk.bytes, before, "field={field} value={value}");
        assert_eq!(disk.writes, 0);
    }
}

#[test]
fn replay_cannot_write_into_its_own_log() {
    let (mut disk, mut journal) = fixture();
    commit_record(&mut disk, &mut journal);
    let at = (journal.start + journal.circ_off + 16) as usize;
    disk.bytes[at..at + 8].copy_from_slice(&(journal.start / DEV_BSIZE).to_le_bytes());
    let before = disk.bytes.clone();
    assert!(matches!(
        journal.replay(&mut disk, 2 * 1024 * 1024),
        Err(UfsError::Corrupt(_))
    ));
    assert_eq!(disk.bytes, before);
}

#[test]
fn replay_scan_read_error_drops_the_partial_map_without_writes() {
    let (mut disk, mut journal) = fixture();
    let mut off = journal.circ_off;
    append_extent(
        &mut disk,
        &journal,
        &mut off,
        WAPBL_WC_BLOCKS,
        4096,
        &[0x11; 512],
    );
    let second = off;
    append_extent(
        &mut disk,
        &journal,
        &mut off,
        WAPBL_WC_BLOCKS,
        4608,
        &[0x22; 512],
    );
    seal(&mut disk, &mut journal, off, CIRC_OFFSET);
    disk.read_failure_offset = Some(journal.start + second);
    let before = disk.bytes.clone();
    disk.writes = 0;
    assert_eq!(journal.replay(&mut disk, 1024 * 1024), Err(UfsError::Io));
    assert_eq!(disk.bytes, before);
    assert_eq!(disk.writes, 0);
}

#[test]
fn every_interrupted_replay_home_write_and_reset_is_retryable() {
    for cut in 0..=3 {
        let (mut disk, mut journal) = fixture();
        let mut off = journal.circ_off;
        append_extent(
            &mut disk,
            &journal,
            &mut off,
            WAPBL_WC_BLOCKS,
            4096,
            &[0x11; 1024],
        );
        seal(&mut disk, &mut journal, off, CIRC_OFFSET);
        let committed_log = disk.bytes[journal.start as usize..].to_vec();
        disk.writes = 0;
        disk.write_failure_after = Some(cut);
        let result = journal.replay(&mut disk, 1024 * 1024);
        if cut < 3 {
            assert_eq!(result, Err(UfsError::Io), "cut={cut}");
            assert_eq!(&disk.bytes[journal.start as usize..], committed_log);
        } else {
            result.unwrap();
        }
        disk.write_failure_after = None;
        journal.replay(&mut disk, 1024 * 1024).unwrap();
        assert_eq!(&disk.bytes[4096..5120], &[0x11; 1024]);
        assert!(!journal.is_dirty(&mut disk).unwrap());
    }
}

#[test]
fn wrapped_and_full_rings_and_zero_checksum_headers_replay() {
    for full in [false, true] {
        let (mut disk, mut journal) = fixture();
        journal.circ_size = 2048;
        format_log(&mut disk, journal.start, 3072, 512).unwrap();
        let tail = journal.circ_off + journal.circ_size - DEV_BSIZE;
        let mut off = tail;
        let data = vec![0x3c; if full { 1536 } else { 1024 }];
        append_extent(&mut disk, &journal, &mut off, WAPBL_WC_BLOCKS, 4096, &data);
        seal(&mut disk, &mut journal, off, tail);
        // NetBSD writes no checksum. Exercise replay, not just header parsing.
        let slot = (journal.start + u64::from(journal.generation % 2) * DEV_BSIZE) as usize;
        disk.bytes[slot + 8..slot + 12].fill(0);
        journal.replay(&mut disk, 1024 * 1024).unwrap();
        assert_eq!(&disk.bytes[4096..4096 + data.len()], data);
        assert!(!journal.is_dirty(&mut disk).unwrap());
    }
}

#[test]
fn circular_helpers_refuse_invalid_ranges_without_panics_or_writes() {
    for (off, delta, start, size) in [
        (u64::MAX, 512, 1024, 4096),
        (1024, 512, 1024, u64::MAX),
        (512, 512, 1024, 4096),
        (1024, 0, 1024, 0),
        (1024, 4608, 1024, 4096),
    ] {
        assert!(matches!(
            circ_advance(off, delta, start, size),
            Err(UfsError::Corrupt(_))
        ));
    }
    let (mut disk, mut journal) = fixture();
    journal.circ_size = 512;
    assert!(
        journal
            .circ_read(&mut disk, u64::MAX, &mut [0; 512])
            .is_err()
    );
    assert!(
        journal
            .circ_write(&mut disk, CIRC_OFFSET, &[0; 1024])
            .is_err()
    );
    assert_eq!(disk.writes, 0);
}
