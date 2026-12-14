// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Additional-sector lookup/insertion boundaries on real formatted directories.

use super::*;
use crate::mkfs::{MkfsOptions, format};
use crate::{IoError, MountOptions, Ufs};

struct Disk(Vec<u8>);

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        buf.copy_from_slice(self.0.get(start..end).ok_or(IoError)?);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        self.0
            .get_mut(start..end)
            .ok_or(IoError)?
            .copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn fixture(version: u8, block_size: u32) -> (Disk, Ino, Ino, Vec<u8>, Ino) {
    let opts = MkfsOptions {
        size: 16 * 1024 * 1024,
        version,
        block_size,
        fragment_size: block_size / 8,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "directory-boundary",
        timestamp: 1_767_225_600,
    };
    let mut ufs = format(Disk(vec![0; opts.size as usize]), &opts).unwrap();
    let root = ufs.root();
    let lf = ufs.lookup(root, b"lost+found").unwrap();
    let mut last_name = Vec::new();
    let mut last = 0;
    for fill in b'a'..=b'c' {
        // dirsiz=244: dot/dotdot + two entries fills sector zero exactly.
        let name = vec![fill; 235];
        last = ufs.create(lf, &name, 0o644, 0, 0).unwrap();
        last_name = name;
    }
    let located = ufs.lookup_entry(lf, &last_name).unwrap().unwrap();
    assert_eq!(
        located.offset, 512,
        "fixture did not cross a directory sector"
    );
    let file = ufs.create(root, b"victim", 0o644, 0, 0).unwrap();
    ufs.write(file, 0, b"orphan payload must survive").unwrap();
    let mut disk = ufs.unmount().unwrap();
    assert!(check(&mut disk, Mode::ReadOnly).unwrap().clean_after);
    (disk, lf, last, last_name, file)
}

#[test]
fn checker_lookup_visits_every_directory_sector() {
    for version in [1, 2] {
        for block_size in [4096, 8192] {
            let (mut disk, lf, target, name, _) = fixture(version, block_size);
            let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
            assert_eq!(
                checker.lookup_entry(lf, &name).unwrap(),
                Some(target),
                "checker ignored a live entry beyond the first sector"
            );
        }
    }
}

#[test]
fn checker_insertion_uses_available_later_directory_sectors() {
    for version in [1, 2] {
        for block_size in [4096, 8192] {
            let (mut disk, lf, target, _, _) = fixture(version, block_size);
            let before = disk.0.clone();
            let (extent, first_sector) = {
                let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
                let inode = checker.read_inode(lf).unwrap();
                let extent = checker.fs.frag_offset(inode.db[0]).unwrap() as usize;
                assert!(
                    checker
                        .insert_entry(lf, &inode, b"recovered", target, dtype(FileType::Regular))
                        .unwrap(),
                    "first sector is full but the second has space"
                );
                (extent, before[extent..extent + UFS_DIRBLKSIZ].to_vec())
            };
            assert_eq!(&disk.0[..extent], &before[..extent]);
            assert_eq!(&disk.0[extent..extent + UFS_DIRBLKSIZ], first_sector);
            assert_eq!(&disk.0[extent + 1024..], &before[extent + 1024..]);
            let mut ufs = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
            assert_eq!(ufs.lookup(lf, b"recovered").unwrap(), target);
        }
    }
}

#[test]
fn repair_reconnects_orphan_when_only_later_lost_found_sector_has_space() {
    for version in [1, 2] {
        for block_size in [4096, 8192] {
            let (disk, lf, _, _, victim) = fixture(version, block_size);
            let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
            let root = ufs.root();
            let located = ufs.lookup_entry(root, b"victim").unwrap().unwrap();
            let inode = ufs.load_inode(root).unwrap();
            let offset = ufs.fs.frag_offset(inode.db[0]).unwrap() + located.offset;
            let mut disk = ufs.unmount().unwrap();
            disk.0[offset as usize..offset as usize + 4].fill(0);
            let report = check(&mut disk, Mode::Repair).unwrap();
            assert!(
                report.clean_after,
                "available reconnection space ignored: {:?}",
                report.findings
            );
            assert!(check(&mut disk, Mode::ReadOnly).unwrap().clean_after);
            let mut ufs = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
            let name = alloc_crate::format!("#{victim}");
            assert_eq!(ufs.lookup(lf, name.as_bytes()).unwrap(), victim);
            let mut payload = [0; 27];
            let length = ufs.read(victim, 0, &mut payload).unwrap();
            assert_eq!(&payload[..length], b"orphan payload must survive");
            for fill in b'a'..=b'c' {
                assert!(ufs.lookup(lf, &vec![fill; 235]).is_ok());
            }
        }
    }
}

#[test]
fn directory_helpers_never_treat_fragment_slack_as_directory_space() {
    for version in [1, 2] {
        // 1024-byte fragments retain sector 1 physically, even after logical
        // EOF is restricted to the exactly-full sector 0.
        let (mut disk, lf, target, name, _) = fixture(version, 8192);
        {
            let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
            let mut inode = checker.read_inode(lf).unwrap();
            inode.size = UFS_DIRBLKSIZ as u64;
            checker.write_inode(lf, &inode).unwrap();
        }
        let before = disk.0.clone();
        {
            let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
            assert_eq!(checker.lookup_entry(lf, &name).unwrap(), None);
            let inode = checker.read_inode(lf).unwrap();
            assert!(
                !checker
                    .insert_entry(lf, &inode, b"recovered", target, dtype(FileType::Regular))
                    .unwrap()
            );
        }
        assert_eq!(disk.0, before, "helper wrote outside logical directory EOF");
    }
}

#[test]
fn directory_helpers_cover_later_filesystem_blocks_without_crossing_eof() {
    for version in [1, 2] {
        let (disk, lf, target, _, _) = fixture(version, 4096);
        let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
        let mut final_name = Vec::new();
        for index in 0..40 {
            let name = alloc_crate::format!("{index:03}{}", "z".repeat(232)).into_bytes();
            ufs.create(lf, &name, 0o644, 0, 0).unwrap();
            final_name = name;
        }
        let located = ufs.lookup_entry(lf, &final_name).unwrap().unwrap();
        assert!(located.offset >= 4096 && located.offset % 4096 > 0);
        let mut disk = ufs.unmount().unwrap();
        let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
        assert!(checker.lookup_entry(lf, &final_name).unwrap().is_some());
        let inode = checker.read_inode(lf).unwrap();
        assert!(
            checker
                .insert_entry(lf, &inode, b"added", target, dtype(FileType::Regular))
                .unwrap()
        );
    }
}
