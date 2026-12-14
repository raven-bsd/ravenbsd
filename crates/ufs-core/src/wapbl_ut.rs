// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::blockio::BlockIo;

struct MemDisk(Vec<u8>);

impl BlockIo for MemDisk {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        let src = self.0.get(start..end).ok_or(IoError)?;
        buf.copy_from_slice(src);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        let dst = self.0.get_mut(start..end).ok_or(IoError)?;
        dst.copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn test_journal(start: u64, size: u64) -> Journal {
    Journal {
        start,
        block_size: 512,
        circ_off: CIRC_OFFSET,
        circ_size: (size - CIRC_OFFSET) & !(DEV_BSIZE - 1),
        head: 0,
        tail: 0,
        generation: 0,
        active: true,
        pending: BTreeMap::new(),
        inodes: BTreeMap::new(),
        committed_inodes: BTreeMap::new(),
        checkpointed: false,
    }
}

fn committed_log(disk: &mut MemDisk, journal: &mut Journal, blocks: &[(u64, u8)]) -> u64 {
    for (offset, value) in blocks {
        journal.stage(*offset, &vec![*value; 512]);
    }
    let mut off = journal.circ_off;
    journal
        .write_block_records(disk, &mut off)
        .expect("records");
    journal.generation = 1;
    let header = journal.make_header(off, 0);
    journal.write_header(disk, &header).expect("header");
    off
}

#[test]
fn header_round_trip() {
    let mut raw = vec![0u8; LOG_BLOCK];
    let header = JournalHeader {
        checksum: 0,
        generation: 7,
        head: 4096,
        tail: 1024,
        circ_off: CIRC_OFFSET,
        circ_size: 1 << 20,
        log_bshift: 9,
        fs_bshift: 9,
    };
    encode_header(&mut raw, &header).expect("encode");
    let parsed = parse_header(&raw, LOG_BLOCK as u32)
        .expect("parse")
        .expect("header");
    assert_eq!(parsed.generation, 7);
    assert_eq!(parsed.head, 4096);
    assert_eq!(parsed.tail, 1024);
    assert_eq!(parsed.circ_off, CIRC_OFFSET);
    assert_eq!(parsed.circ_size, 1 << 20);
}

#[test]
fn checksum_rejects_damage() {
    let mut raw = vec![0u8; LOG_BLOCK];
    let header = JournalHeader {
        checksum: 0,
        generation: 1,
        head: 0,
        tail: 0,
        circ_off: CIRC_OFFSET,
        circ_size: 4096,
        log_bshift: 9,
        fs_bshift: 9,
    };
    encode_header(&mut raw, &header).expect("encode");
    raw[12] ^= 0x40;
    assert!(
        parse_header(&raw, LOG_BLOCK as u32)
            .expect("parse")
            .is_none()
    );
}

#[test]
fn zero_checksum_is_netbsd_compatible() {
    let mut raw = vec![0u8; LOG_BLOCK];
    write_u32(&mut raw, 0, WAPBL_WC_HEADER).expect("type");
    write_i32(&mut raw, 4, LOG_BLOCK as i32).expect("len");
    write_u32(&mut raw, 12, 3).expect("generation");
    write_u32(&mut raw, 40, 9).expect("log shift");
    write_u32(&mut raw, 44, 9).expect("fs shift");
    write_i64(&mut raw, 64, CIRC_OFFSET as i64).expect("circ");
    write_i64(&mut raw, 72, 4096).expect("size");
    assert!(
        parse_header(&raw, LOG_BLOCK as u32)
            .expect("parse")
            .is_some()
    );
}

#[test]
fn circular_advance_wraps() {
    assert_eq!(circ_advance(1024, 512, 1024, 4096).expect("advance"), 1536);
    assert_eq!(circ_advance(4608, 512, 1024, 4096).expect("advance"), 1024);
    assert_eq!(circ_advance(1024, 2048, 1024, 4096).expect("advance"), 3072);
}

#[test]
fn overlap_copy_works() {
    let mut buf = [0u8; 8];
    copy_overlap(4, &[1, 2, 3, 4], 6, &mut buf);
    assert_eq!(buf, [3, 4, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn checksum_is_stable() {
    assert_eq!(header_checksum(b""), 0x811c_9dc5);
    assert_ne!(header_checksum(b"a"), header_checksum(b"b"));
}

#[test]
fn block_records_replay_to_the_filesystem() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    let mut journal = test_journal(1024 * 1024, 1024 * 1024);
    committed_log(&mut disk, &mut journal, &[(4096, 0x11), (8192, 0x22)]);
    let mut replay = test_journal(1024 * 1024, 1024 * 1024);
    replay.replay(&mut disk, 2 * 1024 * 1024).expect("replay");
    assert_eq!(&disk.0[4096..4608], &[0x11; 512]);
    assert_eq!(&disk.0[8192..8704], &[0x22; 512]);
    let (head, tail) = replay
        .read_header(&mut disk)
        .expect("header")
        .map(|header| (header.head, header.tail))
        .unwrap_or((0, 0));
    assert_eq!((head, tail), (0, 0));
}

#[test]
fn last_staged_version_wins() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    let mut journal = test_journal(1024 * 1024, 1024 * 1024);
    journal.stage(4096, &[0x33; 512]);
    journal.stage(4096, &[0x44; 512]);
    let mut off = journal.circ_off;
    journal
        .write_block_records(&mut disk, &mut off)
        .expect("records");
    journal.generation = 1;
    let header = journal.make_header(off, 0);
    journal.write_header(&mut disk, &header).expect("header");
    let mut replay = test_journal(1024 * 1024, 1024 * 1024);
    replay.replay(&mut disk, 2 * 1024 * 1024).expect("replay");
    assert_eq!(&disk.0[4096..4608], &[0x44; 512]);
}

#[test]
fn committed_torn_tail_is_rejected_without_writes() {
    let mut disk = MemDisk(vec![0u8; 4 * 1024 * 1024]);
    let mut journal = test_journal(1024 * 1024, 2 * 1024 * 1024);
    // 32 blocks make two BLOCKS records; damage the second record header.
    let blocks: Vec<(u64, u8)> = (0..32)
        .map(|index| (4096 + index * 512, 0x80 | (index as u8 & 0x7f)))
        .collect();
    let mut off = journal.circ_off;
    for (offset, value) in &blocks {
        journal.stage(*offset, &vec![*value; 512]);
    }
    journal
        .write_block_records(&mut disk, &mut off)
        .expect("records");
    journal.generation = 1;
    let header = journal.make_header(off, 0);
    journal.write_header(&mut disk, &header).expect("header");
    // The second BLOCKS record starts after the first 31 blocks.
    let second = journal.circ_off + 512 + 31 * 512;
    disk.0[(1024 * 1024 + second) as usize..(1024 * 1024 + second + 4) as usize]
        .copy_from_slice(&0u32.to_le_bytes());
    let before = disk.0.clone();
    let mut replay = test_journal(1024 * 1024, 2 * 1024 * 1024);
    assert!(matches!(
        replay.replay(&mut disk, 4 * 1024 * 1024),
        Err(UfsError::Corrupt(_))
    ));
    assert_eq!(
        disk.0, before,
        "invalid committed transaction must not be partially replayed"
    );
}

#[test]
fn inodes_are_returned_for_cleanup() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    let mut journal = test_journal(1024 * 1024, 1024 * 1024);
    journal.note_inode(42, 0o100644);
    journal.note_inode(43, 0);
    let mut off = journal.circ_off;
    journal
        .write_inode_records(&mut disk, &mut off)
        .expect("inodes");
    journal.generation = 1;
    let header = journal.make_header(off, 0);
    journal.write_header(&mut disk, &header).expect("header");
    let mut replay = test_journal(1024 * 1024, 1024 * 1024);
    let inodes = replay.replay(&mut disk, 2 * 1024 * 1024).expect("replay");
    assert_eq!(inodes, vec![(42, 0o100644), (43, 0)]);
}

#[test]
fn empty_log_is_clean() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    format_log(&mut disk, 1024 * 1024, 1024 * 1024, 512).expect("format log");
    let journal = test_journal(1024 * 1024, 1024 * 1024);
    assert!(!journal.is_dirty(&mut disk).expect("dirty"));
}

#[test]
fn commit_stages_and_resets() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    format_log(&mut disk, 1024 * 1024, 1024 * 1024, 512).expect("format");
    let mut journal = test_journal(1024 * 1024, 1024 * 1024);
    journal.start(&mut disk).expect("start");
    journal.stage(4096, &[0x55; 512]);
    journal.stage(8192, &[0x66; 512]);
    journal.commit(&mut disk).expect("commit");
    assert_eq!(&disk.0[4096..4608], &[0x55; 512]);
    assert_eq!(&disk.0[8192..8704], &[0x66; 512]);
    assert!(!journal.is_dirty(&mut disk).expect("dirty"));
    assert!(journal.pending.is_empty());
}

#[test]
fn block_record_has_the_netbsd_layout() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    let mut journal = test_journal(1024 * 1024, 1024 * 1024);
    journal.stage(4096, &[0x77; 512]);
    let mut off = journal.circ_off;
    journal
        .write_block_records(&mut disk, &mut off)
        .expect("record");
    let start = (1024 * 1024 + journal.circ_off) as usize;
    assert_eq!(read_u32(&disk.0, start).expect("type"), WAPBL_WC_BLOCKS);
    assert_eq!(read_i32(&disk.0, start + 4).expect("len"), 1024);
    assert_eq!(read_i32(&disk.0, start + 8).expect("count"), 1);
    assert_eq!(read_u64(&disk.0, start + 16).expect("daddr"), 8);
    assert_eq!(read_i32(&disk.0, start + 28).expect("dlen"), 512);
}

#[test]
fn circular_io_wraps() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    let journal = test_journal(1024 * 1024, 3 * 1024);
    let start = journal.circ_off + journal.circ_size - 400;
    let data = vec![0x5a; 1000];
    journal.circ_write(&mut disk, start, &data).expect("write");
    let mut read = vec![0u8; 1000];
    journal
        .circ_read(&mut disk, start, &mut read)
        .expect("read");
    assert_eq!(read, data);
}

#[test]
fn bad_header_geometry_is_rejected() {
    let journal = test_journal(1024 * 1024, 1024 * 1024);
    let mut header = journal.make_header(0, 0);
    header.circ_off = 0;
    assert!(journal.validate_header(&header).is_err());
    header = journal.make_header(0, 0);
    header.head = header.circ_off + header.circ_size;
    assert!(journal.validate_header(&header).is_err());
}

#[test]
fn generation_selects_the_newer_header() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    let journal = test_journal(1024 * 1024, 1024 * 1024);
    let older = JournalHeader {
        checksum: 0,
        generation: 3,
        head: 0,
        tail: 0,
        circ_off: CIRC_OFFSET,
        circ_size: journal.circ_size,
        log_bshift: 9,
        fs_bshift: 9,
    };
    let newer = JournalHeader {
        generation: 4,
        ..older.clone()
    };
    journal.write_header(&mut disk, &older).expect("old");
    let mut newer_journal = test_journal(1024 * 1024, 1024 * 1024);
    newer_journal.generation = 4;
    newer_journal.write_header(&mut disk, &newer).expect("new");
    let found = newer_journal
        .read_header(&mut disk)
        .expect("read")
        .expect("header");
    assert_eq!(found.generation, 4);
}

#[test]
fn revocation_removes_a_logged_block() {
    let mut disk = MemDisk(vec![0u8; 2 * 1024 * 1024]);
    let mut journal = test_journal(1024 * 1024, 1024 * 1024);
    let mut off = journal.circ_off;
    let mut blocks = vec![0u8; 512];
    write_u32(&mut blocks, 0, WAPBL_WC_BLOCKS).expect("type");
    write_i32(&mut blocks, 4, 1024).expect("len");
    write_i32(&mut blocks, 8, 1).expect("count");
    write_u64(&mut blocks, 16, 8).expect("daddr");
    write_i32(&mut blocks, 28, 512).expect("dlen");
    journal.circ_write(&mut disk, off, &blocks).expect("blocks");
    off = circ_advance(off, 512, journal.circ_off, journal.circ_size).expect("advance");
    journal
        .circ_write(&mut disk, off, &[0xaa; 512])
        .expect("data");
    off = circ_advance(off, 512, journal.circ_off, journal.circ_size).expect("advance");
    let mut revoke = vec![0u8; 512];
    write_u32(&mut revoke, 0, WAPBL_WC_REVOCATIONS).expect("type");
    write_i32(&mut revoke, 4, 512).expect("len");
    write_i32(&mut revoke, 8, 1).expect("count");
    write_u64(&mut revoke, 16, 8).expect("daddr");
    write_i32(&mut revoke, 28, 512).expect("dlen");
    journal.circ_write(&mut disk, off, &revoke).expect("revoke");
    off = circ_advance(off, 512, journal.circ_off, journal.circ_size).expect("advance");
    journal.generation = 1;
    let header = journal.make_header(off, 0);
    journal.write_header(&mut disk, &header).expect("header");
    let mut replay = test_journal(1024 * 1024, 1024 * 1024);
    replay.replay(&mut disk, 2 * 1024 * 1024).expect("replay");
    assert_eq!(&disk.0[4096..4608], &[0; 512]);
}
