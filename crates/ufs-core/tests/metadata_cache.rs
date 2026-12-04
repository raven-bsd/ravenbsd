// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K666: directory scan read counts and metadata-cache invalidation.

mod common;

use common::{SharedDisk, VecDisk, load_gz, vectors_dir};
use ufs_core::{Ino, MountOptions, SetAttr, Ufs, UfsError};

fn mount_rw(name: &str) -> Ufs<VecDisk> {
    let path = vectors_dir().join("golden").join(format!("{name}.img.gz"));
    let data = load_gz(&path);
    Ufs::mount(VecDisk::new(data), MountOptions { read_only: false }).expect("writable mount")
}

fn mount_shared(name: &str) -> (Ufs<SharedDisk>, SharedDisk) {
    let path = vectors_dir().join("golden").join(format!("{name}.img.gz"));
    let disk = SharedDisk::new(load_gz(&path));
    let ufs = Ufs::mount(disk.clone(), MountOptions { read_only: true }).expect("read-only mount");
    (ufs, disk)
}

fn u16le(data: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([data[off], data[off + 1]])
}

fn u32le(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn i32le(data: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn u64le(data: &[u8], off: usize) -> u64 {
    let mut value = [0u8; 8];
    value.copy_from_slice(&data[off..off + 8]);
    u64::from_le_bytes(value)
}

/// Byte offset of the golden image's root directory block (UFS2, 256-byte inodes).
fn root_dir_offset(data: &[u8]) -> usize {
    let superblock = 8192usize;
    let fsize = u32le(data, superblock + 52) as usize;
    let iblkno = i32le(data, superblock + 16) as usize;
    let root_inode = iblkno * fsize + 2 * 256;
    let block = u64le(data, root_inode + 112) as usize;
    block * fsize
}

/// Find one on-disk record by name and return its byte offset.
fn find_record(data: &[u8], block: usize, name: &[u8]) -> Option<usize> {
    let mut pos = 0usize;
    while pos + 8 <= 512 {
        let reclen = u16le(data, block + pos + 4) as usize;
        let namlen = data[block + pos + 7] as usize;
        if reclen < 8 || !reclen.is_multiple_of(4) || pos + reclen > 512 {
            return None;
        }
        let start = block + pos + 8;
        let end = start.checked_add(namlen)?;
        if data.get(start..end) == Some(name) {
            return Some(block + pos);
        }
        pos += reclen;
    }
    None
}

/// Every on-disk record in one 512-byte directory sector, as (offset, reclen).
fn records(data: &[u8], block: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= 512 {
        let reclen = u16le(data, block + pos + 4) as usize;
        if reclen < 8 || !reclen.is_multiple_of(4) || pos + reclen > 512 {
            out.push((block + pos, reclen));
            break;
        }
        out.push((block + pos, reclen));
        pos += reclen;
    }
    out
}

fn names(ufs: &mut Ufs<VecDisk>, dir: Ino) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    ufs.readdir(dir, 0, &mut |entry, _| {
        out.push(entry.name.clone());
        true
    })
    .expect("readdir");
    out
}

#[test]
fn directory_scan_reads_each_sector_once() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    let dir = ufs
        .mkdir(root, b"k666-scan", 0o755, 1000, 100)
        .expect("mkdir");

    let mut created = Vec::new();
    for index in 0..40u32 {
        let name = format!("entry-{index:02}-padding-name");
        ufs.create(dir, name.as_bytes(), 0o644, 1000, 100)
            .expect("create");
        created.push(name);
    }

    let size = ufs.getattr(dir).expect("attr").size;
    assert_eq!(size % 512, 0, "directory size is sector aligned");
    let sectors = size / 512;
    assert!(sectors >= 3, "directory spans at least three sectors");

    ufs.reset_cache_stats();
    let seen = names(&mut ufs, dir);
    assert_eq!(seen.len(), 42, "dot, dotdot and 40 entries");
    let stats = ufs.cache_stats();
    assert_eq!(
        stats.directory_sectors_read, sectors,
        "one sector read per scanned sector"
    );
    assert!(
        stats.directory_records >= seen.len() as u64,
        "every live record was parsed"
    );

    let last = created.last().expect("last name");
    ufs.reset_cache_stats();
    let ino = ufs.lookup(dir, last.as_bytes()).expect("lookup last");
    assert_ne!(ino, 0);
    assert_eq!(
        ufs.cache_stats().directory_sectors_read,
        sectors,
        "lookup reaches the last sector without re-reading earlier sectors"
    );
}

#[test]
fn empty_directory_scan_reads_one_sector() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    let dir = ufs
        .mkdir(root, b"k666-empty", 0o755, 1000, 100)
        .expect("mkdir");

    ufs.reset_cache_stats();
    let seen = names(&mut ufs, dir);
    assert_eq!(seen, vec![b".".to_vec(), b"..".to_vec()]);
    let stats = ufs.cache_stats();
    assert_eq!(stats.directory_sectors_read, 1);
    assert!(stats.directory_records >= 2);
}

#[test]
fn every_record_ends_on_a_sector_boundary() {
    let (ufs, disk) = mount_shared("ufs2-b4096");
    drop(ufs);
    let data = disk.data.borrow();
    let block = root_dir_offset(&data);
    let records = records(&data, block);
    assert!(!records.is_empty());
    let (last_offset, last_len) = *records.last().expect("last record");
    assert_eq!(last_offset + last_len, block + 512);
}

#[test]
fn malformed_record_length_is_rejected() {
    let (mut ufs, disk) = mount_shared("ufs2-b4096");
    let block = root_dir_offset(&disk.data.borrow());
    let dot = find_record(&disk.data.borrow(), block, b".").expect("dot record");
    disk.data.borrow_mut()[dot + 4..dot + 6].copy_from_slice(&0u16.to_le_bytes());

    let error = ufs.lookup(ufs.root(), b"empty").expect_err("zero reclen");
    assert!(matches!(error, UfsError::Corrupt(_)), "got {error:?}");
}

#[test]
fn record_crossing_the_sector_is_rejected() {
    let (mut ufs, disk) = mount_shared("ufs2-b4096");
    let block = root_dir_offset(&disk.data.borrow());
    let dot = find_record(&disk.data.borrow(), block, b".").expect("dot record");
    disk.data.borrow_mut()[dot + 4..dot + 6].copy_from_slice(&516u16.to_le_bytes());

    let error = ufs
        .lookup(ufs.root(), b"empty")
        .expect_err("oversized reclen");
    assert!(matches!(error, UfsError::Corrupt(_)), "got {error:?}");
}

#[test]
fn deleted_entry_is_skipped() {
    let (mut ufs, disk) = mount_shared("ufs2-b4096");
    let block = root_dir_offset(&disk.data.borrow());
    let empty = find_record(&disk.data.borrow(), block, b"empty").expect("empty record");
    disk.data.borrow_mut()[empty..empty + 4].copy_from_slice(&0u32.to_le_bytes());

    assert_eq!(ufs.lookup(ufs.root(), b"empty"), Err(UfsError::NotFound));
    let mut seen = Vec::new();
    ufs.readdir(ufs.root(), 0, &mut |entry, _| {
        seen.push(entry.name.clone());
        true
    })
    .expect("readdir");
    assert!(!seen.iter().any(|name| name == b"empty"));
}

#[test]
fn inode_cache_hits_and_misses_are_counted() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    ufs.reset_cache_stats();
    let first = ufs.getattr(root).expect("first attr");
    let second = ufs.getattr(root).expect("second attr");
    assert_eq!(first, second);
    let stats = ufs.cache_stats();
    assert!(stats.inode_misses >= 1, "first lookup misses");
    assert!(stats.inode_hits >= 1, "second lookup hits");
}

#[test]
fn chmod_invalidates_the_cached_inode() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    let ino = ufs
        .create(root, b"k666-chmod", 0o600, 1000, 100)
        .expect("create");
    assert_eq!(ufs.getattr(ino).expect("attr").mode, 0o600);
    let before = ufs.cache_stats().inode_invalidations;

    ufs.setattr(
        ino,
        SetAttr {
            mode: Some(0o640),
            ..SetAttr::default()
        },
    )
    .expect("chmod");

    assert_eq!(ufs.getattr(ino).expect("attr after chmod").mode, 0o640);
    assert!(
        ufs.cache_stats().inode_invalidations > before,
        "chmod dropped the cached permission"
    );
}

#[test]
fn chown_invalidates_the_cached_inode() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    let ino = ufs
        .create(root, b"k666-chown", 0o644, 1000, 100)
        .expect("create");
    assert_eq!(ufs.getattr(ino).expect("attr").uid, 1000);
    let before = ufs.cache_stats().inode_invalidations;

    ufs.setattr(
        ino,
        SetAttr {
            uid: Some(2000),
            gid: Some(200),
            ..SetAttr::default()
        },
    )
    .expect("chown");

    let attr = ufs.getattr(ino).expect("attr after chown");
    assert_eq!((attr.uid, attr.gid), (2000, 200));
    assert!(ufs.cache_stats().inode_invalidations > before);
}

#[test]
fn rename_invalidates_the_parent_and_moves_the_entry() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    let dir = ufs
        .mkdir(root, b"k666-mv", 0o755, 1000, 100)
        .expect("mkdir");
    let ino = ufs.create(dir, b"old", 0o644, 1000, 100).expect("create");
    assert_eq!(ufs.getattr(dir).expect("attr").ino, dir);
    let before = ufs.cache_stats().inode_invalidations;

    ufs.rename(dir, b"old", dir, b"new").expect("rename");

    assert_eq!(ufs.lookup(dir, b"new").expect("new name"), ino);
    assert_eq!(ufs.lookup(dir, b"old"), Err(UfsError::NotFound));
    assert!(ufs.cache_stats().inode_invalidations > before);
}

#[test]
fn unlink_and_reuse_do_not_leave_a_stale_inode() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    let first = ufs
        .create(root, b"k666-reuse", 0o600, 1000, 100)
        .expect("create");
    assert_eq!(ufs.getattr(first).expect("attr").mode, 0o600);
    ufs.unlink(root, b"k666-reuse").expect("unlink");

    let second = ufs
        .create(root, b"k666-reuse", 0o640, 1000, 100)
        .expect("recreate");
    let attr = ufs.getattr(second).expect("attr after reuse");
    assert_eq!(attr.mode, 0o640);
    assert_eq!(attr.nlink, 1);
    if second == first {
        assert_eq!(attr.mode, 0o640, "reused inode is not the stale one");
    }
}

#[test]
fn link_and_symlink_invalidate_the_parent() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    let target = ufs
        .create(root, b"k666-target", 0o644, 1000, 100)
        .expect("create");
    let dir = ufs
        .mkdir(root, b"k666-links", 0o755, 1000, 100)
        .expect("mkdir");
    let before = ufs.cache_stats().inode_invalidations;

    ufs.link(dir, b"hard", target).expect("link");
    ufs.symlink(dir, b"sym", b"k666-target", 1000, 100)
        .expect("symlink");

    assert_eq!(ufs.lookup(dir, b"hard").expect("hard link"), target);
    let sym = ufs.lookup(dir, b"sym").expect("symlink");
    assert_ne!(sym, target);
    assert!(ufs.cache_stats().inode_invalidations > before);
}

#[test]
fn block_cache_hits_and_write_invalidation() {
    let mut ufs = mount_rw("ufs2-b4096");
    let root = ufs.root();
    let file = ufs
        .create(root, b"k666-blocks", 0o644, 1000, 100)
        .expect("create");
    ufs.write(file, 0, b"hello").expect("write");
    ufs.reset_cache_stats();

    let mut buffer = [0u8; 5];
    assert_eq!(ufs.read(file, 0, &mut buffer).expect("first read"), 5);
    assert_eq!(&buffer, b"hello");
    assert_eq!(ufs.read(file, 0, &mut buffer).expect("second read"), 5);
    let stats = ufs.cache_stats();
    assert!(stats.block_misses >= 1, "first data block read misses");
    assert!(stats.block_hits >= 1, "second data block read hits");

    let before = stats.block_invalidations;
    ufs.write(file, 0, b"world").expect("overwrite");
    assert!(ufs.cache_stats().block_invalidations > before);
    assert_eq!(ufs.read(file, 0, &mut buffer).expect("read after write"), 5);
    assert_eq!(&buffer, b"world");
}
