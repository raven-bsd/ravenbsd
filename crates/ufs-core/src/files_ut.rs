// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the filesystem-side atomic range reservation.

use super::*;
use crate::blockio::BlockIo;
use crate::error::IoError;
use crate::mkfs::{MkfsOptions, format};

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

fn create_file(fs: &mut Ufs<MemDisk>) -> Ino {
    fs.create(fs.root(), b"f", 0o644, 0, 0).expect("create")
}

#[test]
fn fallocate_allocates_an_existing_hole_and_preserves_data() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let ino = create_file(&mut fs);
    fs.write(ino, 0, b"hello").expect("write");
    // Growing through truncate leaves block 1 sparse: size and tail block only.
    fs.truncate(ino, 3 * 4096).expect("sparse grow");
    let sparse = fs.getattr(ino).expect("attr");
    assert_eq!(sparse.size, 3 * 4096);
    let before = sparse.blocks;

    fs.fallocate(ino, 4096, 4096).expect("reserve hole");

    let reserved = fs.getattr(ino).expect("attr");
    assert_eq!(reserved.size, 3 * 4096);
    assert_eq!(reserved.blocks, before + 8);
    let mut data = vec![0u8; 3 * 4096];
    let count = fs.read(ino, 0, &mut data).expect("read");
    assert_eq!(count, data.len());
    assert_eq!(&data[..5], b"hello");
    assert!(data[5..].iter().all(|byte| *byte == 0));
}

#[test]
fn fallocate_growth_reserves_every_block() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let ino = create_file(&mut fs);

    fs.fallocate(ino, 0, 3 * 4096).expect("reserve range");

    let attr = fs.getattr(ino).expect("attr");
    assert_eq!(attr.size, 3 * 4096);
    assert_eq!(attr.blocks, 3 * 8, "every block in the range is allocated");
}

#[test]
fn fallocate_never_shrinks_a_grown_file() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let ino = create_file(&mut fs);
    fs.write(ino, 0, &vec![7u8; 3 * 4096]).expect("write");

    fs.fallocate(ino, 0, 4096).expect("smaller range");

    let attr = fs.getattr(ino).expect("attr");
    assert_eq!(attr.size, 3 * 4096);
    let mut data = vec![0u8; 3 * 4096];
    fs.read(ino, 0, &mut data).expect("read");
    assert!(data.iter().all(|byte| *byte == 7));
}

#[test]
fn fallocate_refused_reservation_leaves_the_size() {
    let mut fs = filesystem(1024 * 1024);
    let ino = create_file(&mut fs);
    fs.write(ino, 0, b"data").expect("write");

    assert_eq!(fs.fallocate(ino, 0, 1 << 40), Err(UfsError::NoSpace));

    let attr = fs.getattr(ino).expect("attr");
    assert_eq!(attr.size, 4);
    let mut data = [0u8; 4];
    fs.read(ino, 0, &mut data).expect("read");
    assert_eq!(&data, b"data");
}

#[test]
fn fallocate_rejects_a_directory_and_a_zero_length() {
    let mut fs = filesystem(4 * 1024 * 1024);
    assert_eq!(fs.fallocate(fs.root(), 0, 1), Err(UfsError::IsDir));
    let ino = create_file(&mut fs);
    assert_eq!(fs.fallocate(ino, 0, 0), Err(UfsError::Invalid));
}

#[test]
fn shrink_leaves_a_zero_tail_that_a_later_grow_does_not_reveal() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let ino = create_file(&mut fs);
    let payload = vec![0x41u8; 3 * 4096];
    fs.write(ino, 0, &payload).expect("write");

    let keep = 4096 + 17;
    fs.truncate(ino, keep as u64).expect("shrink");
    assert_eq!(fs.getattr(ino).expect("attr").size, keep as u64);
    let mut data = vec![0u8; keep];
    fs.read(ino, 0, &mut data).expect("read shrink");
    assert!(data.iter().all(|byte| *byte == 0x41));

    fs.truncate(ino, 4300)
        .expect("grow inside the retained fragment");
    let mut data = vec![0u8; 4300];
    fs.read(ino, 0, &mut data).expect("read grown fragment");
    assert!(data[..keep].iter().all(|byte| *byte == 0x41));
    assert!(
        data[keep..].iter().all(|byte| *byte == 0),
        "the shrink left stale bytes past the new EOF"
    );

    fs.write(ino, 4200, b"Z")
        .expect("write into retained fragment");
    let mut data = vec![0u8; 4201];
    fs.read(ino, 0, &mut data).expect("read retained fragment");
    assert!(data[..keep].iter().all(|byte| *byte == 0x41));
    assert_eq!(data[4200], b'Z');
}
