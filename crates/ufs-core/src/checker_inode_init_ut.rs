// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Recovery allocations must obey the normal UFS2 lazy-initialization frontier.

use super::*;
use crate::mkfs::{MkfsOptions, format};
use crate::{IoError, MountOptions, Ufs};

#[derive(Clone)]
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

fn options(version: u8, block_size: u32) -> MkfsOptions<'static> {
    MkfsOptions {
        size: 16 * 1024 * 1024,
        version,
        block_size,
        fragment_size: block_size / 8,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "checker-inode-init",
        timestamp: 1_767_225_600,
    }
}

fn cg_offset(fs: &Superblock, cg: u32) -> usize {
    fs.frag_offset(fs.cgstart(cg).unwrap() + fs.cblkno as u64)
        .unwrap() as usize
}

fn inode_offset(fs: &Superblock, ino: Ino) -> usize {
    let (block, slot) = fs.ino_to_fsba(ino).unwrap();
    fs.frag_offset(block).unwrap() as usize + slot * fs.inode_size()
}

fn unrepaired_at_frontier(version: u8, block_size: u32) -> (Disk, Ino, u32) {
    let opts = options(version, block_size);
    let mut ufs = format(Disk(vec![0; opts.size as usize]), &opts).unwrap();
    let root = ufs.root();
    let old_lf = ufs.lookup(root, b"lost+found").unwrap();
    ufs.rmdir(root, b"lost+found").unwrap();
    ufs.inactive(old_lf).unwrap();
    let limit = 2 * ufs.fs.inopb;
    let victim = ufs.create(root, b"victim", 0o644, 0, 0).unwrap();
    assert_eq!(victim, 3);
    ufs.write(victim, 0, b"retain recovered payload").unwrap();
    for index in 4..limit {
        let name = alloc_crate::format!("f{index}");
        assert_eq!(
            ufs.create(root, name.as_bytes(), 0o644, 0, 0).unwrap(),
            index
        );
    }
    ufs.sync().unwrap();
    if version == 2 {
        let offset = cg_offset(&ufs.fs, 0) + CG_INITEDIBLK_OFF;
        assert_eq!(read_u32_from(&ufs.disk.0, offset).unwrap(), limit);
    }
    let located = ufs.lookup_entry(root, b"victim").unwrap().unwrap();
    let mut parent = ufs.load_inode(root).unwrap();
    ufs.dir_remove_entry(root, &mut parent, &located).unwrap();
    (ufs.unmount().unwrap(), victim, limit)
}

#[test]
fn recovery_created_lost_found_advances_the_initialized_inode_frontier() {
    for block_size in [4096, 8192] {
        let (mut disk, victim, limit) = unrepaired_at_frontier(2, block_size);
        assert!(check(&mut disk, Mode::Repair).unwrap().clean_after);
        let mut ufs = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
        let lf = ufs.lookup(ufs.root(), b"lost+found").unwrap();
        assert_eq!(lf, limit);
        let offset = cg_offset(&ufs.fs, lf / ufs.fs.ipg) + CG_INITEDIBLK_OFF;
        assert!(read_u32_from(&ufs.disk.0, offset).unwrap() > lf % ufs.fs.ipg);
        let name = alloc_crate::format!("#{victim}");
        assert_eq!(ufs.lookup(lf, name.as_bytes()).unwrap(), victim);
    }
}

#[test]
fn recovery_created_lost_found_survives_later_allocations_across_blocks() {
    for version in [1, 2] {
        for block_size in [4096, 8192] {
            let (mut disk, victim, limit) = unrepaired_at_frontier(version, block_size);
            assert!(check(&mut disk, Mode::Repair).unwrap().clean_after);
            assert!(check(&mut disk, Mode::ReadOnly).unwrap().clean_after);
            let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
            let root = ufs.root();
            let lf = ufs.lookup(root, b"lost+found").unwrap();
            assert_eq!(lf, limit);
            for index in 0..3 * ufs.fs.inopb {
                let name = alloc_crate::format!("after-{index}");
                assert!(ufs.create(root, name.as_bytes(), 0o644, 0, 0).unwrap() > limit);
            }
            let mut disk = ufs.unmount().unwrap();
            assert!(check(&mut disk, Mode::ReadOnly).unwrap().clean_after);
            let mut ufs = Ufs::mount(disk, MountOptions { read_only: true }).unwrap();
            assert!(
                ufs.getattr(lf).is_ok(),
                "later allocation erased lost+found"
            );
            let name = alloc_crate::format!("#{victim}");
            assert_eq!(ufs.lookup(lf, name.as_bytes()).unwrap(), victim);
            let mut data = [0; 24];
            let length = ufs.read(victim, 0, &mut data).unwrap();
            assert_eq!(&data[..length], b"retain recovered payload");
        }
    }
}

#[test]
fn rebuilt_frontier_covers_live_neighbors_without_rewriting_their_inodes() {
    for block_size in [4096, 8192] {
        let opts = options(2, block_size);
        let mut ufs = format(Disk(vec![0; opts.size as usize]), &opts).unwrap();
        let limit = 2 * ufs.fs.inopb;
        let mut neighbor = 0;
        for index in 4..limit + 3 {
            let name = alloc_crate::format!("live-{index}");
            neighbor = ufs
                .create(ufs.root(), name.as_bytes(), 0o640, 123, 456)
                .unwrap();
        }
        ufs.write(neighbor, 0, b"neighbor stays live").unwrap();
        let cg = cg_offset(&ufs.fs, 0);
        let raw = inode_offset(&ufs.fs, neighbor);
        let inode_size = ufs.fs.inode_size();
        let mut disk = ufs.unmount().unwrap();
        disk.0[cg + CG_INITEDIBLK_OFF..cg + CG_INITEDIBLK_OFF + 4]
            .copy_from_slice(&limit.to_le_bytes());
        let before = disk.0.clone();
        let report = check(&mut disk, Mode::ReadOnly).unwrap();
        assert!(
            !report.clean_after,
            "a live inode beyond the frontier was called clean"
        );
        assert_eq!(disk.0, before, "read-only detection changed the disk");
        assert!(check(&mut disk, Mode::Repair).unwrap().clean_after);
        assert_eq!(
            &disk.0[raw..raw + inode_size],
            &before[raw..raw + inode_size]
        );
        let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).unwrap();
        ufs.create(ufs.root(), b"later", 0o644, 0, 0).unwrap();
        let mut bytes = [0; 19];
        let length = ufs.read(neighbor, 0, &mut bytes).unwrap();
        assert_eq!(&bytes[..length], b"neighbor stays live");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Read,
    Write,
    Flush,
}

struct OrderedDisk {
    live: Disk,
    durable: Disk,
    events: Vec<Event>,
    cut: Option<(usize, bool)>,
    write_through: bool,
}

impl OrderedDisk {
    fn new(disk: Disk, write_through: bool) -> Self {
        Self {
            live: disk.clone(),
            durable: disk,
            events: Vec::new(),
            cut: None,
            write_through,
        }
    }

    fn event(&mut self, event: Event) -> Result<bool, IoError> {
        let ordinal = self.events.len();
        self.events.push(event);
        if self.cut == Some((ordinal, false)) {
            return Err(IoError);
        }
        Ok(self.cut == Some((ordinal, true)))
    }
}

impl BlockIo for OrderedDisk {
    fn size_bytes(&self) -> u64 {
        self.live.size_bytes()
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let fail = self.event(Event::Read)?;
        self.live.read_at(offset, buf)?;
        if fail { Err(IoError) } else { Ok(()) }
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let fail = self.event(Event::Write)?;
        self.live.write_at(offset, buf)?;
        if self.write_through {
            self.durable.write_at(offset, buf)?;
        }
        if fail { Err(IoError) } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<(), IoError> {
        let fail = self.event(Event::Flush)?;
        self.durable = self.live.clone();
        if fail { Err(IoError) } else { Ok(()) }
    }
}

#[test]
fn frontier_publication_orders_initialization_and_propagates_every_io_failure() {
    let (mut base, _, limit) = unrepaired_at_frontier(2, 4096);
    {
        let checker = Checker::new(&mut base, Mode::ReadOnly).unwrap();
        let start = inode_offset(&checker.fs, limit);
        let end = inode_offset(&checker.fs, limit + 2 * checker.fs.inopb);
        // Free mode/size/pointers remain zero, but uninitialized spare bytes
        // are not guaranteed zero. Initialization must clear those as well.
        for raw in checker.disk.0[start..end].chunks_exact_mut(checker.fs.inode_size()) {
            raw[240..256].fill(0xa5);
        }
    }
    let mut success = OrderedDisk::new(base.clone(), false);
    let (cg, start, end, inopb, inode_size) = {
        let mut checker = Checker::new(&mut success, Mode::Repair).unwrap();
        checker.scan_inodes().unwrap();
        let start = inode_offset(&checker.fs, limit);
        let end = inode_offset(&checker.fs, limit + 2 * checker.fs.inopb);
        let values = (
            cg_offset(&checker.fs, 0),
            start,
            end,
            checker.fs.inopb,
            checker.fs.inode_size(),
        );
        checker.disk.events.clear();
        checker
            .initialize_recovery_inode(limit + checker.fs.inopb)
            .unwrap();
        values
    };
    let events = success.events.clone();
    assert_eq!(
        events,
        [
            Event::Read,
            Event::Read,
            Event::Write,
            Event::Read,
            Event::Write,
            Event::Flush,
            Event::Write,
            Event::Flush
        ]
    );
    for write_through in [false, true] {
        for after in [false, true] {
            for cut in 0..events.len() {
                let mut disk = OrderedDisk::new(base.clone(), write_through);
                {
                    let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
                    checker.scan_inodes().unwrap();
                    checker.disk.events.clear();
                    checker.disk.cut = Some((cut, after));
                    assert_eq!(
                        checker.initialize_recovery_inode(limit + inopb),
                        Err(UfsError::Io),
                        "cut={cut} after={after} write_through={write_through}"
                    );
                }
                let frontier = read_u32_from(&disk.durable.0, cg + CG_INITEDIBLK_OFF).unwrap();
                if frontier > limit {
                    assert_eq!(frontier, limit + 2 * inopb);
                    for raw in disk.durable.0[start..end].chunks_exact(inode_size) {
                        assert_ne!(&raw[80..84], &[0; 4]);
                        assert!(
                            raw[..80]
                                .iter()
                                .chain(raw[84..].iter())
                                .all(|byte| *byte == 0)
                        );
                    }
                }
                assert_eq!(&disk.durable.0[..cg], &base.0[..cg]);
            }
        }
    }
}

#[test]
fn recovery_inode_is_never_written_before_the_frontier_is_durable() {
    let (base, _, limit) = unrepaired_at_frontier(2, 4096);
    // helper: group read, inode-block read/write, initialized-data flush,
    // frontier write, frontier flush. Fail either barrier, before or after it.
    for cut in [3, 5] {
        for after in [false, true] {
            let mut disk = OrderedDisk::new(base.clone(), true);
            let offset = {
                let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
                checker.scan_inodes().unwrap();
                let offset = inode_offset(&checker.fs, limit);
                checker.disk.events.clear();
                checker.disk.cut = Some((cut, after));
                assert_eq!(checker.create_lost_found(), Err(UfsError::Io));
                offset
            };
            assert_eq!(&disk.durable.0[offset..offset + 2], &[0, 0]);
        }
    }
}

struct PublicationDisk {
    disk: OrderedDisk,
    inode_offset: u64,
    frontier_offset: usize,
    inode: Ino,
    publications: usize,
}

impl BlockIo for PublicationDisk {
    fn size_bytes(&self) -> u64 {
        self.disk.size_bytes()
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        self.disk.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        if offset <= self.inode_offset {
            let slot = (self.inode_offset - offset) as usize;
            if let Some(mode) = buf.get(slot..slot.saturating_add(2))
                && mode != [0, 0]
            {
                let frontier = read_u32_from(&self.disk.durable.0, self.frontier_offset).unwrap();
                assert!(
                    frontier > self.inode,
                    "inode published before durable frontier"
                );
                self.publications += 1;
            }
        }
        self.disk.write_at(offset, buf)
    }

    fn flush(&mut self) -> Result<(), IoError> {
        self.disk.flush()
    }
}

#[test]
fn recovery_publication_requires_a_durable_frontier_even_with_buffered_writes() {
    let (mut base, _, limit) = unrepaired_at_frontier(2, 4096);
    let (inode_offset, frontier_offset) = {
        let checker = Checker::new(&mut base, Mode::ReadOnly).unwrap();
        (
            inode_offset(&checker.fs, limit) as u64,
            cg_offset(&checker.fs, 0) + CG_INITEDIBLK_OFF,
        )
    };
    for write_through in [false, true] {
        let mut disk = PublicationDisk {
            disk: OrderedDisk::new(base.clone(), write_through),
            inode_offset,
            frontier_offset,
            inode: limit,
            publications: 0,
        };
        {
            let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
            checker.scan_inodes().unwrap();
            assert_eq!(checker.create_lost_found().unwrap(), Some(limit));
        }
        assert_eq!(
            disk.publications, 1,
            "control never observed the actual inode write"
        );
    }
}

#[test]
fn initialization_refuses_readonly_and_invalid_frontiers_without_writes() {
    let (mut disk, _, limit) = unrepaired_at_frontier(2, 4096);
    let before = disk.0.clone();
    {
        let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
        assert_eq!(
            checker.initialize_recovery_inode(limit),
            Err(UfsError::ReadOnly)
        );
    }
    assert_eq!(disk.0, before);
    {
        let checker = Checker::new(&mut disk, Mode::Repair).unwrap();
        let offset = cg_offset(&checker.fs, 0) + CG_INITEDIBLK_OFF;
        write_u32_at(&mut checker.disk.0, offset, checker.fs.ipg + 1).unwrap();
    }
    let before = disk.0.clone();
    {
        let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
        assert!(matches!(
            checker.initialize_recovery_inode(limit),
            Err(UfsError::Corrupt(_))
        ));
    }
    assert_eq!(disk.0, before);
}

#[test]
fn initialization_never_writes_past_the_inode_table_into_file_data() {
    let (base, _, limit) = unrepaired_at_frontier(2, 4096);
    let mut disk = OrderedDisk::new(base, true);
    {
        let mut checker = Checker::new(&mut disk, Mode::Repair).unwrap();
        checker.scan_inodes().unwrap();
        // Model malformed inode-table geometry after the ordinary scan. A new
        // initializer must check its complete destination before its first write.
        checker.fs.dblkno = checker.fs.iblkno + checker.fs.frag as i32;
        checker.disk.events.clear();
        assert_eq!(
            checker.initialize_recovery_inode(limit),
            Err(UfsError::Corrupt("recovery inode table"))
        );
    }
    assert!(!disk.events.contains(&Event::Write));
    assert!(!disk.events.contains(&Event::Flush));
    assert_eq!(disk.live.0, disk.durable.0);
}
