// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S797: sequential extent coalescing and bounded read-ahead.
//!
//! Every row counts the lower `BlockIo::read_at` requests and bytes, which is the
//! device boundary the ticket's read/byte/request counters name. Data rows compare the
//! returned bytes with the golden manifest digest, so a coalesced read is proven to
//! return the exact requested bytes and not only fewer requests.

mod common;

use std::cell::Cell;
use std::rc::Rc;

use common::{load_gz, load_manifest, sha256, vectors_dir};
use ufs_core::{BlockIo, Ino, IoError, MountOptions, Ufs};

/// Lower-boundary read counters shared with the [`CountingDisk`].
#[derive(Clone, Default)]
struct ReadCounters {
    requests: Rc<Cell<u64>>,
    bytes: Rc<Cell<u64>>,
}

impl ReadCounters {
    fn reset(&self) {
        self.requests.set(0);
        self.bytes.set(0);
    }

    fn requests(&self) -> u64 {
        self.requests.get()
    }

    fn bytes(&self) -> u64 {
        self.bytes.get()
    }
}

/// A byte-backed device that records every read request handled by `BlockIo`.
struct CountingDisk {
    data: Vec<u8>,
    counters: ReadCounters,
}

impl CountingDisk {
    fn new(data: Vec<u8>, counters: ReadCounters) -> Self {
        Self { data, counters }
    }
}

impl BlockIo for CountingDisk {
    fn size_bytes(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        let src = self.data.get(start..end).ok_or(IoError)?;
        buf.copy_from_slice(src);
        self.counters.requests.set(self.counters.requests.get() + 1);
        self.counters
            .bytes
            .set(self.counters.bytes.get() + buf.len() as u64);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        let dst = self.data.get_mut(start..end).ok_or(IoError)?;
        dst.copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn mount(name: &str, read_only: bool) -> (Ufs<CountingDisk>, ReadCounters) {
    let path = vectors_dir().join("golden").join(format!("{name}.img.gz"));
    let counters = ReadCounters::default();
    let disk = CountingDisk::new(load_gz(&path), counters.clone());
    let ufs = Ufs::mount(disk, MountOptions { read_only }).expect("mount image");
    (ufs, counters)
}

/// Look up one root entry and load its inode so the counters start at the data path.
fn open_root(ufs: &mut Ufs<CountingDisk>, counters: &ReadCounters, name: &[u8]) -> (Ino, u64) {
    let ino = ufs.lookup(ufs.root(), name).expect("lookup");
    let attr = ufs.getattr(ino).expect("getattr");
    counters.reset();
    (ino, attr.size)
}

fn manifest_sha(name: &str, path: &str) -> [u8; 32] {
    let manifest = load_manifest(
        &vectors_dir()
            .join("expected")
            .join(format!("{name}.manifest")),
    );
    let entry = manifest
        .iter()
        .find(|entry| entry.path == path)
        .expect("manifest entry");
    let text = entry.sha256.as_deref().expect("regular file digest");
    let mut digest = [0u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).expect("hex digest");
    }
    digest
}

/// The golden whole-file bytes, read through a plain `VecDisk` mount.
fn golden_bytes(name: &str, path: &[u8]) -> Vec<u8> {
    let mut ufs = common::mount_image(name);
    let ino = ufs.lookup(ufs.root(), path).expect("lookup");
    let size = ufs.getattr(ino).expect("getattr").size;
    let mut data = vec![0u8; usize::try_from(size).expect("size")];
    assert_eq!(ufs.read(ino, 0, &mut data).expect("read"), data.len());
    data
}

/// One whole-file read of a contiguous direct extent is one lower request.
#[test]
fn sequential_read_coalesces_contiguous_extent() {
    let (mut ufs, counters) = mount("ufs2-b4096", true);
    let (ino, size) = open_root(&mut ufs, &counters, b"blocks12.bin");
    let mut data = vec![0u8; usize::try_from(size).expect("size")];
    assert_eq!(ufs.read(ino, 0, &mut data).expect("read"), data.len());
    assert_eq!(
        sha256::digest(&data),
        manifest_sha("ufs2-b4096", "/blocks12.bin"),
        "coalesced bytes differ from the golden file"
    );
    assert_eq!(
        counters.requests(),
        1,
        "12 contiguous blocks are one lower request"
    );
    assert_eq!(
        counters.bytes(),
        size,
        "one request carries the exact byte range"
    );
}

/// Single and double indirect extents stay correct and are read in bounded runs.
#[test]
fn sequential_read_coalesces_indirect_extents() {
    let (mut ufs, counters) = mount("ufs2-b4096", true);
    let (ino, size) = open_root(&mut ufs, &counters, b"blocks600.bin");
    let mut data = vec![0u8; usize::try_from(size).expect("size")];
    assert_eq!(ufs.read(ino, 0, &mut data).expect("read"), data.len());
    assert_eq!(
        sha256::digest(&data),
        manifest_sha("ufs2-b4096", "/blocks600.bin"),
        "indirect extent bytes differ from the golden file"
    );
    // 600 blocks are read in 16-block MAXPHYS runs (38 data requests). The indirect
    // blocks share the same bounded 32-entry cache as the data, so a run can evict the
    // pointer block the next extent walk needs and re-read it; the per-block path issued
    // 622 requests, so both bounds below are far outside that.
    assert!(
        counters.requests() <= 64,
        "600 blocks coalesce into bounded runs, got {} requests",
        counters.requests()
    );
    assert!(
        counters.bytes() <= size + 32 * 4096,
        "data plus bounded indirect re-reads, got {} bytes",
        counters.bytes()
    );
}

/// A partial tail block reads exactly the file bytes.
#[test]
fn sequential_read_keeps_fragment_tail() {
    let (mut ufs, counters) = mount("ufs2-b4096", true);
    let (ino, size) = open_root(&mut ufs, &counters, b"frag7k.bin");
    let mut data = vec![0u8; usize::try_from(size).expect("size")];
    assert_eq!(ufs.read(ino, 0, &mut data).expect("read"), data.len());
    assert_eq!(
        sha256::digest(&data),
        manifest_sha("ufs2-b4096", "/frag7k.bin")
    );
    assert_eq!(counters.requests(), 1);
    assert_eq!(
        counters.bytes(),
        2 * 4096,
        "the two blocks holding the 7 KiB fragment"
    );
}

/// A whole-block forward request prefetches one bounded window ahead.
#[test]
fn sequential_read_prefetches_a_bounded_window() {
    let bsize = 4096u64;
    let golden = golden_bytes("ufs2-b4096", b"blocks12.bin");

    // A 2-block request in the middle of the extent prefetches the full 4-block window.
    let (mut ufs, counters) = mount("ufs2-b4096", true);
    let (ino, size) = open_root(&mut ufs, &counters, b"blocks12.bin");
    let mut data = vec![0u8; 2 * bsize as usize];
    assert_eq!(ufs.read(ino, 0, &mut data).expect("read"), data.len());
    assert_eq!(
        data.as_slice(),
        &golden[..2 * bsize as usize],
        "demand bytes"
    );
    assert_eq!(
        counters.requests(),
        2,
        "one demand request and one prefetch request"
    );
    assert_eq!(
        counters.bytes(),
        6 * bsize,
        "two demand blocks and a four-block window"
    );
    assert_eq!(size, 12 * bsize);

    // Near the tail the window is capped by EOF, never overrunning the last block.
    let (mut ufs, counters) = mount("ufs2-b4096", true);
    let (ino, _) = open_root(&mut ufs, &counters, b"blocks12.bin");
    let mut data = vec![0u8; 2 * bsize as usize];
    assert_eq!(
        ufs.read(ino, 7 * bsize, &mut data).expect("tail read"),
        data.len()
    );
    assert_eq!(
        data.as_slice(),
        &golden[7 * bsize as usize..9 * bsize as usize]
    );
    assert_eq!(
        counters.bytes(),
        5 * bsize,
        "two demand blocks and the three blocks left before EOF"
    );

    // The last prefetched block is served from the cache with no lower request.
    let mut tail = vec![0u8; bsize as usize];
    let requests = counters.requests();
    let bytes = counters.bytes();
    assert_eq!(
        ufs.read(ino, 11 * bsize, &mut tail).expect("cached tail"),
        tail.len()
    );
    assert_eq!(tail.as_slice(), &golden[11 * bsize as usize..]);
    assert_eq!(counters.requests(), requests, "no lower request at EOF");
    assert_eq!(counters.bytes(), bytes, "no lower bytes at EOF");
}

/// A single-block read is not evidence of a stream: exactly one request, one block.
#[test]
fn random_single_block_read_does_not_prefetch() {
    let (mut ufs, counters) = mount("ufs2-b4096", true);
    let (ino, _) = open_root(&mut ufs, &counters, b"blocks12.bin");
    let mut data = vec![0u8; 4096];
    assert_eq!(ufs.read(ino, 6 * 4096, &mut data).expect("read"), 4096);
    assert_eq!(counters.requests(), 1);
    assert_eq!(counters.bytes(), 4096);
}

/// A backward read is not a sequential continuation and reads only its own block.
#[test]
fn backward_single_block_read_does_not_prefetch() {
    let (mut ufs, counters) = mount("ufs2-b4096", true);
    let (ino, _) = open_root(&mut ufs, &counters, b"blocks12.bin");
    let mut data = vec![0u8; 4096];
    assert_eq!(
        ufs.read(ino, 10 * 4096, &mut data).expect("read high"),
        4096
    );
    assert_eq!(counters.requests(), 1);
    assert_eq!(counters.bytes(), 4096);
    assert_eq!(ufs.read(ino, 2 * 4096, &mut data).expect("read low"), 4096);
    assert_eq!(counters.requests(), 2);
    assert_eq!(counters.bytes(), 8192);
}

/// A hole stops read-ahead and reads as zeros.
#[test]
fn read_ahead_stops_at_hole() {
    let (mut ufs, counters) = mount("ufs2-b4096", false);
    let root = ufs.root();
    let ino = ufs.alloc_inode(root, 0o100644).expect("alloc inode");
    let bsize = 4096u64;
    let head = vec![0x5au8; 2 * bsize as usize];
    let tail = vec![0xa5u8; bsize as usize];
    ufs.write(ino, 0, &head).expect("head write");
    ufs.write(ino, 3 * bsize, &tail).expect("tail write");

    let size = ufs.getattr(ino).expect("getattr").size;
    assert_eq!(size, 4 * bsize);
    counters.reset();

    let mut data = vec![0u8; 2 * bsize as usize];
    assert_eq!(ufs.read(ino, 0, &mut data).expect("read"), data.len());
    assert_eq!(data.as_slice(), head.as_slice());
    assert_eq!(counters.requests(), 1, "two contiguous blocks, one request");
    assert_eq!(
        counters.bytes(),
        2 * bsize,
        "read-ahead stops at the hole after the request"
    );

    let mut gap = vec![0xffu8; bsize as usize];
    assert_eq!(
        ufs.read(ino, 2 * bsize, &mut gap).expect("hole read"),
        gap.len()
    );
    assert_eq!(gap, vec![0u8; bsize as usize], "the hole reads as zeros");
}

/// A tail read cannot prefetch past EOF.
#[test]
fn read_ahead_stops_at_eof() {
    let (mut ufs, counters) = mount("ufs2-b4096", true);
    let (ino, size) = open_root(&mut ufs, &counters, b"blocks13.bin");
    let mut data = vec![0u8; 3 * 4096];
    assert_eq!(
        ufs.read(ino, size - 3 * 4096, &mut data).expect("read"),
        data.len()
    );
    assert_eq!(
        counters.requests(),
        3,
        "two direct blocks in one run, then the indirect block and its data block"
    );
    assert_eq!(
        counters.bytes(),
        4 * 4096,
        "three data blocks and the indirect block, nothing past EOF"
    );
}
