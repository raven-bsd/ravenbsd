// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Memory-only refusal controls for declared but unsupported journal metadata.

use crate::check::{Mode, check, recover};
use crate::mkfs::{MkfsOptions, format, format_journaled};
use crate::{BlockIo, IoError, MountOptions, Ufs};
use std::cell::RefCell;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const MIB: u64 = 1024 * 1024;

#[derive(Clone)]
struct Disk(Rc<RefCell<(Vec<u8>, usize)>>);

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.0.borrow().0.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let state = self.0.borrow();
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        buf.copy_from_slice(state.0.get(start..end).ok_or(IoError)?);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        state
            .0
            .get_mut(start..end)
            .ok_or(IoError)?
            .copy_from_slice(buf);
        state.1 += 1;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn image(version: u8, journaled: bool) -> (Vec<u8>, Vec<usize>) {
    let disk = Disk(Rc::new(RefCell::new((vec![0; (17 * MIB) as usize], 0))));
    let opts = MkfsOptions {
        size: 17 * MIB,
        version,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "journal-policy",
        timestamp: 1_767_225_600,
    };
    let ufs = if journaled {
        format_journaled(disk, &opts, MIB).unwrap()
    } else {
        format(disk, &opts).unwrap()
    };
    let fs = &ufs.fs;
    let mut offsets = vec![fs.sblockloc as usize];
    for cg in 0..fs.ncg {
        let frag = fs.cgstart(cg).unwrap() + fs.sblkno as u64;
        offsets.push(fs.frag_offset(frag).unwrap() as usize);
    }
    let disk = ufs.unmount().unwrap();
    let bytes = disk.0.borrow().0.clone();
    (bytes, offsets)
}

fn refused_without_writes(bytes: &[u8], label: &str) {
    let fs = [crate::fs::SBLOCK_UFS2, crate::fs::SBLOCK_UFS1]
        .into_iter()
        .find_map(|offset| {
            let start = offset as usize;
            crate::fs::Superblock::parse(
                &bytes[start..start + crate::fs::SBLOCKSIZE as usize],
                offset,
            )
            .ok()
        })
        .expect("fixture must remain a recognized filesystem");
    assert!(
        crate::wapbl::Journal::from_super(&fs, bytes.len() as u64).is_err(),
        "{label}: direct journal construction bypassed feature validation"
    );
    for api in 0..6 {
        let mut disk = Disk(Rc::new(RefCell::new((bytes.to_vec(), 0))));
        let refused = match api {
            0 | 1 => Ufs::mount(
                disk.clone(),
                MountOptions {
                    read_only: api == 0,
                },
            )
            .is_err(),
            2 | 3 => recover(&mut disk, api == 2).is_err(),
            4 => check(&mut disk, Mode::Repair).is_err(),
            _ => check(&mut disk, Mode::ReadOnly).is_err(),
        };
        assert!(
            refused,
            "{label}: API {api} silently accepted unsupported journal metadata"
        );
        let state = disk.0.borrow();
        assert_eq!(state.1, 0, "{label}: API {api} wrote before refusing");
        assert_eq!(&state.0, bytes, "{label}: API {api} changed the image");
    }
}

#[test]
fn malformed_inactive_descriptions_and_active_legacy_flags_are_not_ignored() {
    for version in [1, 2] {
        let (base, offsets) = image(version, true);
        for (journal_version, location, active) in [
            (0, 1, false),
            (1, 0, false),
            (0, 0, true),
            (1, 255, false),
            (1, 3, true),
        ] {
            let mut bytes = base.clone();
            for &offset in &offsets {
                bytes[offset + 864] = journal_version;
                bytes[offset + 865] = location;
                let flags = if active { crate::fs::FS_DOWAPBL } else { 0 };
                bytes[offset + 1312..offset + 1316].copy_from_slice(&flags.to_le_bytes());
            }
            refused_without_writes(&bytes, "incomplete journal description");
        }
    }
}

#[test]
fn unsupported_primary_journal_cannot_fall_back_to_an_older_superblock() {
    let (mut bytes, offsets) = image(2, true);
    for offset in offsets {
        bytes[offset + 864] = 255;
    }
    // Raven mkfs currently places even UFS2's primary at 8192. Construct a
    // recognized 65536 candidate explicitly before installing the older one.
    let first = crate::fs::SBLOCK_UFS2 as usize;
    let start = crate::fs::SBLOCK_UFS1 as usize;
    let end = start + crate::fs::SBLOCKSIZE as usize;
    let primary = bytes[start..end].to_vec();
    bytes[first..first + primary.len()].copy_from_slice(&primary);
    bytes[first + 1000..first + 1008].copy_from_slice(&crate::fs::SBLOCK_UFS2.to_le_bytes());
    crate::fs::Superblock::parse(&bytes[first..first + primary.len()], crate::fs::SBLOCK_UFS2)
        .unwrap();
    // A genuinely parseable older candidate, not an invalid-magic placeholder.
    // It must not be used to bypass the recognized primary's journal feature.
    let (older, _) = image(1, false);
    bytes[start..end].copy_from_slice(&older[start..end]);
    let older = crate::fs::Superblock::parse(&bytes[start..end], crate::fs::SBLOCK_UFS1).unwrap();
    crate::ffs_vfsops::validate(&older, bytes.len() as u64).unwrap();
    let disk = Disk(Rc::new(RefCell::new((bytes.clone(), 0))));
    assert!(matches!(
        Ufs::mount(disk.clone(), MountOptions { read_only: true }),
        Err(crate::UfsError::Unsupported(
            "unknown WAPBL journal version"
        ))
    ));
    assert_eq!(disk.0.borrow().1, 0);
    assert_eq!(disk.0.borrow().0, bytes);
}

#[test]
fn unknown_journal_versions_never_fall_back_to_unjournaled_access() {
    for version in [1, 2] {
        let (base, offsets) = image(version, true);
        for unknown in [2, 255] {
            for active in [false, true] {
                let mut bytes = base.clone();
                for &offset in &offsets {
                    bytes[offset + 864] = unknown;
                    let flags = if active { crate::fs::FS_DOWAPBL } else { 0 };
                    bytes[offset + 1312..offset + 1316].copy_from_slice(&flags.to_le_bytes());
                }
                refused_without_writes(&bytes, "unknown journal version");
            }
        }
    }
}

#[test]
fn active_journal_flag_requires_a_complete_supported_description() {
    for version in [1, 2] {
        for missing_version in [false, true] {
            let (mut bytes, offsets) = image(version, true);
            for offset in offsets {
                if missing_version {
                    bytes[offset + 864] = 0;
                } else {
                    bytes[offset + 865] = 0;
                }
                bytes[offset + 1312..offset + 1316]
                    .copy_from_slice(&crate::fs::FS_DOWAPBL.to_le_bytes());
            }
            refused_without_writes(&bytes, "active flag without journal description");
        }
    }
}

#[test]
fn unsupported_journal_management_flags_require_explicit_offline_handling() {
    for version in [1, 2] {
        let (base, offsets) = image(version, true);
        for flags in [1u32, 2, 0x8000_0000] {
            let mut bytes = base.clone();
            for &offset in &offsets {
                bytes[offset + 868..offset + 872].copy_from_slice(&flags.to_le_bytes());
            }
            refused_without_writes(&bytes, "unsupported journal management flags");
        }
    }
}

#[test]
fn ordinary_clean_journaled_and_nonjournaled_images_remain_usable() {
    for version in [1, 2] {
        for journaled in [false, true] {
            let (bytes, _) = image(version, journaled);
            for read_only in [false, true] {
                let mut disk = Disk(Rc::new(RefCell::new((bytes.clone(), 0))));
                assert!(recover(&mut disk, read_only).unwrap().mounts());
                let ufs = Ufs::mount(disk.clone(), MountOptions { read_only }).unwrap();
                assert_eq!(ufs.is_journaled(), journaled && !read_only);
                ufs.unmount().unwrap();
                if read_only {
                    assert_eq!(disk.0.borrow().1, 0);
                }
            }
        }
    }
}
