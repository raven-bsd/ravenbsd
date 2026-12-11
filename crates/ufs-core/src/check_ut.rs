// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the checker's inode and directory record encoding.

use super::*;

#[test]
fn inode_round_trip_ufs1() {
    let mut raw = [0u8; 128];
    let inode = RawInode {
        mode: 0o100644,
        nlink: 2,
        uid: 1000,
        gid: 100,
        size: 1234,
        blocks: 8,
        flags: 0x10,
        db: [42; UFS_NDADDR],
        ib: [7; UFS_NIADDR],
    };
    encode_inode(false, &mut raw, &inode).expect("encode");
    let decoded = decode_inode(false, &raw).expect("decode");
    assert_eq!(decoded.mode, inode.mode);
    assert_eq!(decoded.nlink, 2);
    assert_eq!(decoded.size, 1234);
    assert_eq!(decoded.blocks, 8);
    assert_eq!(decoded.db[0], 42);
    assert_eq!(decoded.ib[2], 7);
}

#[test]
fn inode_round_trip_ufs2() {
    let mut raw = [0u8; 256];
    let inode = RawInode {
        mode: 0o040755,
        nlink: 3,
        uid: 0,
        gid: 0,
        size: 4096,
        blocks: 8,
        flags: 0,
        db: [99; UFS_NDADDR],
        ib: [5; UFS_NIADDR],
    };
    encode_inode(true, &mut raw, &inode).expect("encode");
    let decoded = decode_inode(true, &raw).expect("decode");
    assert_eq!(decoded.mode, 0o040755);
    assert_eq!(decoded.nlink, 3);
    assert_eq!(decoded.size, 4096);
    assert_eq!(decoded.db[11], 99);
    assert_eq!(decoded.ib[0], 5);
}

#[test]
fn empty_inode_is_recognised() {
    assert!(decode_inode(true, &[0u8; 256]).expect("decode").is_empty());
    let mut raw = [0u8; 128];
    raw[40] = 1;
    assert!(!decode_inode(false, &raw).expect("decode").is_empty());
}

#[test]
fn short_inode_is_rejected() {
    assert!(decode_inode(false, &[0u8; 64]).is_err());
    assert!(decode_inode(true, &[0u8; 64]).is_err());
}

#[test]
fn record_insertion_splits_a_free_record() {
    let mut data = [0u8; UFS_DIRBLKSIZ];
    write_entry_at(&mut data, 0, 2, 4, b".", 12).expect("dot");
    write_entry_at(&mut data, 12, 2, 4, b"..", 500).expect("dotdot");
    assert!(insert_into_block(&mut data, 0, b"hello", 7, 8, dirsiz(5)).expect("insert"));
    let dotdot = dir::parse(&data[12..], 500).expect("parse").expect("entry");
    assert_eq!(dotdot.name, b"..");
    let inserted = dir::parse(&data[24..], 500 - 12)
        .expect("parse")
        .expect("entry");
    assert_eq!(inserted.ino, 7);
    assert_eq!(inserted.name, b"hello");
}

#[test]
fn missing_dot_entries_are_built() {
    let dots = crate::dirwrite::dot_entries(2, 2).expect("dots");
    let dot = dir::parse(&dots, UFS_DIRBLKSIZ)
        .expect("parse")
        .expect("dot");
    assert_eq!(dot.name, b".");
    assert_eq!(dot.ino, 2);
    let dotdot = dir::parse(&dots[12..], UFS_DIRBLKSIZ - 12)
        .expect("parse")
        .expect("dotdot");
    assert_eq!(dotdot.name, b"..");
}

#[test]
fn pointer_round_trip() {
    let mut data = vec![0u8; 32];
    write_pointer_to(&mut data, 2, 0x1234, 8).expect("write");
    assert_eq!(read_pointer_from(&data, 2, 8).expect("read"), 0x1234);
    write_pointer_to(&mut data, 3, 0x55, 4).expect("write");
    assert_eq!(read_pointer_from(&data, 3, 4).expect("read"), 0x55);
}

#[test]
fn roundup_behaves() {
    assert_eq!(roundup(0, 512), 0);
    assert_eq!(roundup(1, 512), 512);
    assert_eq!(roundup(512, 512), 512);
    assert_eq!(roundup_usize(13, 4), 16);
}
