// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Journaled host image construction, with RAM scratch supplied by containment.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use ufs_core::check::{Mode, check};
use ufs_core::{MountOptions, Ufs};
use ufs_mkfs::{FileDisk, MkfsOptions, format_image, format_journaled_image};

const MIB: u64 = 1024 * 1024;
static NEXT_TREE: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let id = NEXT_TREE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ufs-journal-image-{}-{id}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn options(version: u8) -> MkfsOptions<'static> {
    MkfsOptions {
        size: 17 * MIB,
        version,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "journal-image",
        timestamp: 1_767_225_600,
    }
}

#[test]
fn journaled_images_are_deterministic_populated_and_active_on_writable_remount() {
    let scratch = Scratch::new();
    let host = scratch.0.join("tree");
    fs::create_dir(&host).unwrap();
    fs::set_permissions(&host, fs::Permissions::from_mode(0o750)).unwrap();
    let payload: Vec<u8> = (0..65537).map(|n| (n % 251) as u8).collect();
    fs::write(host.join("payload"), &payload).unwrap();
    fs::set_permissions(host.join("payload"), fs::Permissions::from_mode(0o640)).unwrap();
    for (version, fragments) in [1, 2]
        .into_iter()
        .flat_map(|v| [1, 2, 4, 8].map(|f| (v, f)))
    {
        let first = scratch.0.join(format!("v{version}-f{fragments}-first.ufs"));
        let second = scratch
            .0
            .join(format!("v{version}-f{fragments}-second.ufs"));
        let mut opts = options(version);
        opts.fragment_size = opts.block_size / fragments;
        format_journaled_image(&first, &opts, Some(&host), MIB).unwrap();
        format_journaled_image(&second, &opts, Some(&host), MIB).unwrap();
        assert_eq!(fs::metadata(&first).unwrap().len(), opts.size);
        assert_eq!(fs::read(&first).unwrap(), fs::read(&second).unwrap());
        let disk = FileDisk::open(&first).unwrap();
        let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
        assert!(ufs.is_journaled());
        let root = ufs.root();
        assert_eq!(ufs.getattr(root).unwrap().mode, 0o750);
        let file = ufs.lookup(root, b"payload").unwrap();
        assert_eq!(ufs.getattr(file).unwrap().mode, 0o640);
        let mut got = vec![0; payload.len()];
        assert_eq!(ufs.read(file, 0, &mut got).unwrap(), payload.len());
        assert_eq!(got, payload);
        let added = ufs.create(root, b"after-remount", 0o600, 0, 0).unwrap();
        let new_payload = vec![0x5a; 8193];
        assert_eq!(
            ufs.write(added, 0, &new_payload).unwrap(),
            new_payload.len()
        );
        ufs.fsync(added).unwrap();
        ufs.verify_allocation().unwrap();
        let mut disk = ufs.unmount().unwrap();
        let report = check(&mut disk, Mode::ReadOnly).unwrap();
        assert!(report.clean_after, "{:?}", report.findings);
        let mut readonly = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
        assert!(readonly.is_clean());
        let root = readonly.root();
        let added = readonly.lookup(root, b"after-remount").unwrap();
        let mut got = vec![0; new_payload.len()];
        assert_eq!(readonly.read(added, 0, &mut got).unwrap(), got.len());
        assert_eq!(got, new_payload);
        // Keep RAM use independent of the number of geometries exercised.
        fs::remove_file(first).unwrap();
        fs::remove_file(second).unwrap();
    }
}

#[test]
fn explicit_journal_api_never_falls_back_or_resizes_an_invalid_range() {
    let scratch = Scratch::new();
    let path = scratch.0.join("preserve.ufs");
    fs::write(&path, b"invalid-range sentinel").unwrap();
    for log in [0, MIB / 2, MIB + 1, 17 * MIB, 18 * MIB] {
        assert!(format_journaled_image(&path, &options(2), None, log).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid-range sentinel");
    }
    let mut opts = options(2);
    opts.block_size = 0;
    assert!(format_journaled_image(&path, &opts, None, MIB).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"invalid-range sentinel");
    opts = options(2);
    opts.size += 512;
    assert!(format_journaled_image(&path, &opts, None, MIB).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"invalid-range sentinel");
    opts.size = 0;
    assert!(format_journaled_image(&path, &opts, None, MIB).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"invalid-range sentinel");
    let absent = scratch.0.join("must-not-exist.ufs");
    assert!(format_journaled_image(&absent, &options(2), None, 0).is_err());
    assert!(!absent.exists());
}

#[test]
fn legacy_nonjournaled_formatting_remains_explicitly_available() {
    let scratch = Scratch::new();
    let path = scratch.0.join("legacy.ufs");
    format_image(&path, &options(2), None).unwrap();
    let disk = FileDisk::open(&path).unwrap();
    let ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
    assert!(!ufs.is_journaled());
    ufs.unmount().unwrap();
}

#[test]
fn a_journaled_image_can_use_an_existing_file_size() {
    let scratch = Scratch::new();
    let path = scratch.0.join("existing.ufs");
    fs::File::create(&path).unwrap().set_len(17 * MIB).unwrap();
    let mut opts = options(2);
    opts.size = 0;
    format_journaled_image(&path, &opts, None, MIB).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), 17 * MIB);
    let disk = FileDisk::open(&path).unwrap();
    let ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
    assert!(ufs.is_journaled());
    ufs.unmount().unwrap();
}

#[test]
fn journaled_directory_growth_revokes_moved_block_overlays() {
    let scratch = Scratch::new();
    let host = scratch.0.join("tree");
    fs::create_dir_all(host.join("man1")).unwrap();
    let names = [
        "cat.1",
        "cp.1",
        "date.1",
        "df.1",
        "dmesg.1",
        "doas.1",
        "echo.1",
        "hostname.1",
        "ifconfig.1",
        "less.1",
        "ls.1",
        "lsblk.1",
        "man.1",
        "mkdir.1",
        "more.1",
        "mount.1",
        "mv.1",
        "nc.1",
        "netstat.1",
        "ping.1",
        "ps.1",
        "raven.1",
        "raven-completion.1",
        "raven-config.1",
        "raven-doctor.1",
        "raven-status.1",
        "raven-svc.1",
        "raven-theme.1",
        "raven-version.1",
        "rm.1",
        "rmdir.1",
        "route.1",
        "rsh.1",
        "rustc.1",
        "sleep.1",
        "stat.1",
        "svcctl.1",
        "touch.1",
        "umount.1",
        "uname.1",
        "which.1",
    ];
    for name in names {
        fs::write(host.join("man1").join(name), "x").unwrap();
    }
    let image = scratch.0.join("grown.ufs");
    format_journaled_image(&image, &options(2), Some(&host), MIB).unwrap();
    let disk = FileDisk::open(&image).unwrap();
    let mut ufs = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
    let man1 = ufs.lookup(ufs.root(), b"man1").unwrap();
    let mut found = 0usize;
    ufs.readdir(man1, 0, &mut |entry, _| {
        if entry.name != b"." && entry.name != b".." {
            found += 1;
        }
        true
    })
    .unwrap();
    assert_eq!(found, names.len());
    assert!(ufs.lookup(man1, b"rm.1").is_ok());
}
