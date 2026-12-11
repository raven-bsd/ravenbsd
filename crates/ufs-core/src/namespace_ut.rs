// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the namespace-removal / inactive split.
//!
//! NetBSD `ufs_remove` and `ufs_rmdir` only drop the directory reference; the inode and its
//! blocks stay allocated until `ufs_inactive` runs when the last vnode reference is dropped.
//! These tests use the core directly, so they call `inactive` at the point where the provider
//! would call it after the last open description closes.

use super::*;
use crate::error::IoError;
use crate::mkfs::{MkfsOptions, format};
use alloc_crate::vec;
use alloc_crate::vec::Vec;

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

fn filesystem(size: u64) -> Ufs<MemDisk> {
    let options = MkfsOptions::default_ufs2(size, 1);
    format(MemDisk(vec![0u8; size as usize]), &options).expect("format")
}

fn read_all(fs: &mut Ufs<MemDisk>, ino: Ino, len: usize) -> Vec<u8> {
    let mut data = vec![0u8; len];
    let count = fs.read(ino, 0, &mut data).expect("read");
    assert_eq!(count, data.len());
    data
}

#[test]
fn last_unlink_keeps_the_inode_and_data_until_inactive() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let root = fs.root();
    let ino = fs.create(root, b"pinned", 0o644, 0, 0).expect("create");
    fs.write(ino, 0, b"payload").expect("write");
    let free_before = fs.statfs().files_free;

    fs.unlink(root, b"pinned").expect("unlink");
    assert_eq!(fs.lookup(root, b"pinned"), Err(UfsError::NotFound));
    let attr = fs.getattr(ino).expect("zero-link inode stays allocated");
    assert_eq!(attr.nlink, 0);
    assert_eq!(attr.size, 7);
    assert_eq!(read_all(&mut fs, ino, 7), b"payload");
    assert_eq!(fs.statfs().files_free, free_before);

    assert_eq!(fs.inactive(ino), Ok(()));
    assert!(fs.getattr(ino).is_err());
    assert_eq!(fs.statfs().files_free, free_before + 1);
    fs.verify_allocation().expect("verify");
}

#[test]
fn inactive_on_a_linked_inode_keeps_the_file() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let root = fs.root();
    let ino = fs.create(root, b"linked", 0o644, 0, 0).expect("create");
    fs.write(ino, 0, b"still here").expect("write");

    assert_eq!(fs.inactive(ino), Ok(()));
    let attr = fs.getattr(ino).expect("linked inode survives");
    assert_eq!(attr.nlink, 1);
    assert_eq!(read_all(&mut fs, ino, 10), b"still here");
}

#[test]
fn rmdir_keeps_the_unlinked_directory_until_inactive() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let root = fs.root();
    let ino = fs.mkdir(root, b"gone", 0o755, 0, 0).expect("mkdir");
    let free_before = fs.statfs().files_free;

    fs.rmdir(root, b"gone").expect("rmdir");
    assert_eq!(fs.lookup(root, b"gone"), Err(UfsError::NotFound));
    let attr = fs.getattr(ino).expect("removed directory stays allocated");
    assert_eq!(attr.kind, FileType::Directory);
    assert_eq!(attr.nlink, 0);
    assert_eq!(fs.statfs().files_free, free_before);

    assert_eq!(fs.inactive(ino), Ok(()));
    assert!(fs.getattr(ino).is_err());
    assert_eq!(fs.statfs().files_free, free_before + 1);
    fs.verify_allocation().expect("verify");
}

#[test]
fn rename_replacement_keeps_the_target_until_inactive() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let root = fs.root();
    let source = fs.create(root, b"new", 0o644, 0, 0).expect("create new");
    fs.write(source, 0, b"new bytes").expect("write new");
    let target = fs.create(root, b"old", 0o644, 0, 0).expect("create old");
    fs.write(target, 0, b"old").expect("write old");

    fs.rename(root, b"new", root, b"old").expect("rename");
    assert_eq!(fs.lookup(root, b"old").expect("lookup"), source);
    let attr = fs.getattr(target).expect("replaced target stays allocated");
    assert_eq!(attr.nlink, 0);
    assert_eq!(attr.size, 3);
    assert_eq!(read_all(&mut fs, target, 3), b"old");

    assert_eq!(fs.inactive(target), Ok(()));
    assert!(fs.getattr(target).is_err());
    fs.verify_allocation().expect("verify");
}

#[test]
fn rename_over_a_hard_linked_target_only_drops_one_link() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let root = fs.root();
    let source = fs.create(root, b"new", 0o644, 0, 0).expect("create new");
    let target = fs.create(root, b"old", 0o644, 0, 0).expect("create old");
    fs.link(root, b"old-link", target).expect("hard link");

    fs.rename(root, b"new", root, b"old").expect("rename");
    let attr = fs.getattr(target).expect("surviving link");
    assert_eq!(attr.nlink, 1);
    assert_eq!(fs.lookup(root, b"old-link"), Ok(target));
    assert_eq!(fs.lookup(root, b"old"), Ok(source));
}
