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
fn failed_reservation_after_partial_allocation_restores_pager_source() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let ino = create_file(&mut fs);
    let filler = fs.create(fs.root(), b"filler", 0o600, 0, 0).unwrap();
    fs.write(filler, 0, &vec![0; 2 * 1024 * 1024]).unwrap();
    fs.write(ino, 0, b"preserve").unwrap();
    let before = fs.statfs();
    assert_eq!(
        fs.fallocate(ino, 0, 2 * 1024 * 1024),
        Err(UfsError::NoSpace)
    );
    assert_eq!(fs.statfs(), before);
    let mut bytes = [0; 16];
    assert_eq!(fs.read_pager(ino, 0, &mut bytes), Ok(8));
    assert_eq!(&bytes[..8], b"preserve");
}

#[test]
fn allocation_failure_reports_the_committed_write_prefix() {
    let mut fs = filesystem(4 * 1024 * 1024);
    let ino = create_file(&mut fs);
    let input = vec![0x67; 4 * 1024 * 1024];
    let written = fs.write(ino, 0, &input).expect("committed prefix");
    assert!(written > 0 && written < input.len());
    assert_eq!(fs.getattr(ino).unwrap().size, written as u64);
    let mut tail = [0; 8];
    assert_eq!(fs.read_pager(ino, written as u64 - 4, &mut tail), Ok(4));
    assert_eq!(tail, [0x67, 0x67, 0x67, 0x67, 0, 0, 0, 0]);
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

#[test]
fn indirect_tail_allocations_follow_netbsd_full_block_rule() {
    for version in [1, 2] {
        for fragments in [1, 2, 4, 8] {
            let mut opts = MkfsOptions::default_ufs2(16 * 1024 * 1024, 1);
            opts.version = version;
            opts.fragment_size = opts.block_size / fragments;
            let mut fs = format(MemDisk(vec![0; opts.size as usize]), &opts).unwrap();
            let nindir = u64::from(fs.fs.nindir);
            let baseline = fs.statfs();
            for (depth, lbn) in [
                (1, 12),
                (2, 12 + nindir),
                (3, 12 + nindir + nindir * nindir),
            ] {
                for operation in ["write", "truncate", "fallocate"] {
                    let ino = create_file(&mut fs);
                    let start = lbn * 4096;
                    match operation {
                        "write" => {
                            fs.write(ino, start, &[0x6b; 137]).unwrap();
                        }
                        "truncate" => fs.truncate(ino, start + 137).unwrap(),
                        _ => fs.fallocate(ino, start, 137).unwrap(),
                    }
                    let inode = fs.load_inode(ino).unwrap();
                    assert_eq!(
                        fs.allocated_size(&inode, lbn).unwrap(),
                        4096,
                        "UFS{version} frag={fragments} depth={depth} {operation}"
                    );
                    assert_eq!(inode.blocks, (depth + 1) * 8);
                    assert_eq!(
                        fs.bmap(&inode, lbn).unwrap().unwrap() % u64::from(fragments),
                        0
                    );
                    fs.truncate(ino, start + 17).unwrap();
                    assert_eq!(fs.getattr(ino).unwrap().blocks, (depth + 1) * 8);
                    fs.truncate(ino, start + 500).unwrap();
                    let mut data = [0xff; 500];
                    assert_eq!(fs.read(ino, start, &mut data).unwrap(), data.len());
                    let retained = if operation == "write" { 0x6b } else { 0 };
                    assert!(data[..17].iter().all(|&b| b == retained));
                    assert!(data[17..].iter().all(|&b| b == 0));
                    fs.truncate(ino, 0).unwrap();
                    assert_eq!(fs.getattr(ino).unwrap().blocks, 0);
                    fs.unlink(fs.root(), b"f").unwrap();
                    fs.inactive(ino).unwrap();
                    fs.verify_allocation().unwrap();
                    assert_eq!(fs.statfs().blocks_free, baseline.blocks_free);
                }
            }
        }
    }
}
