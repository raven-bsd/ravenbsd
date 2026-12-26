// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Exercise repeated executable/library reads through the production filesystem view.

use std::cell::Cell;
use std::rc::Rc;

use fsd_ufs::{FileSystem, UfsView};
use ufs_core::mkfs::{MkfsOptions, format_journaled};
use ufs_core::{BlockIo, IoError};

struct Disk {
    data: Vec<u8>,
    reads: Rc<Cell<u64>>,
    bytes: Rc<Cell<u64>>,
    writes: Rc<Cell<u64>>,
}

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buffer.len()).ok_or(IoError)?;
        buffer.copy_from_slice(self.data.get(start..end).ok_or(IoError)?);
        self.reads.set(self.reads.get() + 1);
        self.bytes.set(self.bytes.get() + buffer.len() as u64);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buffer: &[u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buffer.len()).ok_or(IoError)?;
        self.data
            .get_mut(start..end)
            .ok_or(IoError)?
            .copy_from_slice(buffer);
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn image() -> Disk {
    let data = if let Ok(path) = std::env::var("RAVEN_TEST_UFS_IMAGE") {
        std::fs::read(path).unwrap()
    } else {
        let size = 16 * 1024 * 1024;
        let disk = Disk {
            data: vec![0; size],
            reads: Rc::new(Cell::new(0)),
            bytes: Rc::new(Cell::new(0)),
            writes: Rc::new(Cell::new(0)),
        };
        let opts = MkfsOptions {
            size: size as u64,
            version: 2,
            block_size: 4096,
            fragment_size: 512,
            bytes_per_inode: 4096,
            minfree: 5,
            label: "launch",
            timestamp: 0,
        };
        let mut ufs = format_journaled(disk, &opts, 1024 * 1024).unwrap();
        let root = ufs.root();
        let usr = ufs.mkdir(root, b"usr", 0o755, 0, 0).unwrap();
        for (dir, name, size) in [
            (b"bin".as_slice(), b"true".as_slice(), 832 * 1024),
            (b"libexec".as_slice(), b"ld-elf.so.1".as_slice(), 192 * 1024),
            (b"lib".as_slice(), b"libc.so.1".as_slice(), 2560 * 1024),
        ] {
            let parent = ufs.mkdir(usr, dir, 0o755, 0, 0).unwrap();
            let ino = ufs.create(parent, name, 0o755, 0, 0).unwrap();
            let bytes: Vec<_> = (0..size).map(|i| (i % 251) as u8).collect();
            assert_eq!(ufs.write(ino, 0, &bytes).unwrap(), bytes.len());
        }
        ufs.unmount().unwrap().data
    };
    Disk {
        data,
        reads: Rc::new(Cell::new(0)),
        bytes: Rc::new(Cell::new(0)),
        writes: Rc::new(Cell::new(0)),
    }
}

fn launch(view: &mut UfsView<Disk>) -> Vec<Vec<u8>> {
    [
        b"/usr/bin/true".as_slice(),
        b"/usr/libexec/ld-elf.so.1".as_slice(),
        b"/usr/lib/libc.so.1".as_slice(),
    ]
    .iter()
    .map(|path| {
        let ino = view.resolve(path).unwrap();
        let mut result = Vec::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let n = view.read(ino, result.len() as u64, &mut buffer).unwrap();
            if n == 0 {
                break;
            }
            result.extend_from_slice(&buffer[..n]);
        }
        assert!(!result.is_empty());
        result
    })
    .collect()
}

#[test]
fn repeated_executable_and_library_reads_do_not_return_to_the_disk() {
    let disk = image();
    let reads = disk.reads.clone();
    let bytes = disk.bytes.clone();
    let mut view = UfsView::mount(disk, true).unwrap();
    reads.set(0);
    bytes.set(0);
    let cold = launch(&mut view);
    eprintln!("cold launch reads={} bytes={}", reads.get(), bytes.get());
    assert!(reads.get() > 0);
    reads.set(0);
    bytes.set(0);
    assert_eq!(launch(&mut view), cold);
    eprintln!("warm launch reads={} bytes={}", reads.get(), bytes.get());
    assert_eq!(
        reads.get(),
        0,
        "warm executable/library working set was evicted"
    );
}

#[test]
fn warm_executable_cache_observes_write_truncate_and_reextension() {
    let mut view = UfsView::mount(image(), false).unwrap();
    let original = launch(&mut view);
    let ino = view.resolve(b"/usr/bin/true").unwrap();
    assert_eq!(view.write(ino, 4094, b"changed").unwrap(), 7);
    let mut expected = original[0].clone();
    expected[4094..4101].copy_from_slice(b"changed");
    assert_eq!(launch(&mut view)[0], expected);
    view.truncate(ino, 4096).unwrap();
    assert_eq!(launch(&mut view)[0], expected[..4096]);
    view.truncate(ino, 8192).unwrap();
    expected.truncate(4096);
    expected.resize(8192, 0);
    assert_eq!(launch(&mut view)[0], expected);
}

#[test]
fn warm_touch_creation_stages_metadata_until_explicit_sync() {
    let disk = image();
    let (reads, writes) = (disk.reads.clone(), disk.writes.clone());
    let mut view = UfsView::mount(disk, false).unwrap();
    assert!(view.is_journaled());
    let parent = view.resolve(b"/usr/bin").unwrap();
    reads.set(0);
    writes.set(0);
    let ino = view
        .create_file_at(parent, b".touch-probe", 0o644, 0, 0, true)
        .unwrap();
    assert_eq!(view.stat(ino).unwrap().size, 0);
    eprintln!("create: reads={} writes={}", reads.get(), writes.get());
    assert_eq!(writes.get(), 0);
    view.sync().unwrap();
    eprintln!("create+sync: reads={} writes={}", reads.get(), writes.get());
    assert!(writes.get() > 0);
}
