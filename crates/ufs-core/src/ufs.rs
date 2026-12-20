// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Attribute/symlink behaviour ported from NetBSD sys/ufs/ufs/ufs_vnops.c
// (revision 36eddebcc36cb0775aa2962005b9c05419a6ff01). The original notices follow.
//
// Copyright (c) 2008, 2020 The NetBSD Foundation, Inc.
// All rights reserved.
//
// This code is derived from software contributed to The NetBSD Foundation
// by Wasabi Systems, Inc.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE NETBSD FOUNDATION, INC. AND CONTRIBUTORS
// ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
// TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
// PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE FOUNDATION OR CONTRIBUTORS
// BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
// CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
// SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
// INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
// CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
// ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
// POSSIBILITY OF SUCH DAMAGE.
//
// Copyright (c) 1982, 1986, 1989, 1993, 1995
//	The Regents of the University of California.  All rights reserved.
// (c) UNIX System Laboratories, Inc.
// All or some portions of this file are derived from material licensed
// to the University of California by American Telephone and Telegraph
// Co. or Unix System Laboratories, Inc. and are reproduced herein with
// the permission of UNIX System Laboratories, Inc.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
// 3. Neither the name of the University nor the names of its contributors
//    may be used to endorse or promote products derived from this software
//    without specific prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY THE REGENTS AND CONTRIBUTORS ``AS IS'' AND
// ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED.  IN NO EVENT SHALL THE REGENTS OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
// OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
// HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
// LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
// OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
// SUCH DAMAGE.

//! Mounted filesystem, caches and the public read-only operations.

use alloc_crate::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc_crate::vec;
use alloc_crate::vec::Vec;

use crate::alloc::csum_total;
use crate::blockio::BlockIo;
use crate::dinode::Inode;
use crate::error::UfsError;
use crate::ffs_vfsops;
use crate::fs::{Csum32, Superblock, UFS_ROOTINO};
use crate::inode as inode_load;
use crate::types::{Attr, DirEntry, FileType, Ino, MountOptions, StatFs};
use crate::ufs_bmap;
use crate::wapbl::Journal;

const INODE_CACHE_SIZE: usize = 64;
const BLOCK_CACHE_SIZE: usize = 32;
const DEV_BSIZE: usize = 512;

#[derive(Clone, Debug)]
pub(crate) struct CachedInode {
    pub(crate) ino: Ino,
    pub(crate) inode: Inode,
}

#[derive(Debug)]
pub(crate) struct CachedBlock {
    pub(crate) frag: u64,
    pub(crate) data: Vec<u8>,
}

/// Metadata-cache and directory-scan counters for one mount.
///
/// Counters are monotonic and saturating. They exist for measurement only and are not part of the
/// on-disk format or the wire protocol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Inode lookups served from the cache.
    pub inode_hits: u64,
    /// Inode lookups that had to read the inode block.
    pub inode_misses: u64,
    /// Cached inodes dropped because a mutation changed their block.
    pub inode_invalidations: u64,
    /// Block lookups served from the cache.
    pub block_hits: u64,
    /// Block lookups that had to read the device.
    pub block_misses: u64,
    /// Cached blocks dropped because a mutation covered them.
    pub block_invalidations: u64,
    /// Directory sectors read by a scan.
    pub directory_sectors_read: u64,
    /// Directory records decoded by a scan.
    pub directory_records: u64,
}

#[derive(Debug, Default)]
pub(crate) struct InodeCache {
    entries: Vec<CachedInode>,
    hits: u64,
    misses: u64,
    invalidations: u64,
}

impl InodeCache {
    pub(crate) fn lookup(&mut self, ino: Ino) -> Option<Inode> {
        match self.entries.iter().find(|entry| entry.ino == ino) {
            Some(entry) => {
                self.hits = self.hits.saturating_add(1);
                Some(entry.inode.clone())
            }
            None => {
                self.misses = self.misses.saturating_add(1);
                None
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn remove(&mut self, index: usize) -> CachedInode {
        self.entries.remove(index)
    }

    pub(crate) fn push(&mut self, entry: CachedInode) {
        self.entries.push(entry);
    }

    pub(crate) fn retain<F>(&mut self, keep: F)
    where
        F: FnMut(&CachedInode) -> bool,
    {
        let before = self.entries.len();
        self.entries.retain(keep);
        let removed = before.saturating_sub(self.entries.len()) as u64;
        self.invalidations = self.invalidations.saturating_add(removed);
    }
}

#[derive(Debug)]
pub(crate) struct BlockCache {
    entries: VecDeque<CachedBlock>,
    capacity: usize,
    hits: u64,
    misses: u64,
    invalidations: u64,
}

impl Default for BlockCache {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            capacity: BLOCK_CACHE_SIZE,
            hits: 0,
            misses: 0,
            invalidations: 0,
        }
    }
}

impl BlockCache {
    pub(crate) fn find(&self, frag: u64) -> Option<usize> {
        self.entries.iter().position(|entry| entry.frag == frag)
    }

    pub(crate) fn get(&self, index: usize) -> Option<&CachedBlock> {
        self.entries.get(index)
    }

    pub(crate) fn last(&self) -> Option<&CachedBlock> {
        self.entries.back()
    }

    /// Detach the oldest clean block before refilling it. A failed read
    /// drops the detached buffer; only completed reads enter the FIFO.
    pub(crate) fn refill_buffer(&mut self, bytes: usize) -> Vec<u8> {
        if self.entries.len() == self.capacity
            && let Some(old) = self.entries.pop_front()
        {
            debug_assert_eq!(old.data.len(), bytes);
            return old.data;
        }
        vec![0; bytes]
    }

    pub(crate) fn push(&mut self, entry: CachedBlock) {
        debug_assert!(self.entries.len() < self.capacity);
        self.entries.push_back(entry);
    }

    pub(crate) fn retain<F>(&mut self, keep: F)
    where
        F: FnMut(&CachedBlock) -> bool,
    {
        let before = self.entries.len();
        self.entries.retain(keep);
        let removed = before.saturating_sub(self.entries.len()) as u64;
        self.invalidations = self.invalidations.saturating_add(removed);
    }
}

/// A mounted UFS1/UFS2 filesystem.
///
/// The type owns the [`BlockIo`] device. All operations take `&mut self`; there is no global
/// state, no locking and no background thread. Drop the value through [`Ufs::into_inner`] to get
/// the device back.
pub struct Ufs<D: BlockIo> {
    pub(crate) disk: D,
    pub(crate) fs: Superblock,
    pub(crate) clock: Option<fn() -> i64>,
    pub(crate) read_only: bool,
    pub(crate) cs: Vec<Csum32>,
    pub(crate) dirty_cgs: Vec<u32>,
    pub(crate) inodes: InodeCache,
    pub(crate) blocks: BlockCache,
    pub(crate) directory_sectors_read: u64,
    pub(crate) directory_records: u64,
    pub(crate) journal: Option<Journal>,
    pub(crate) sync_staging: bool,
    /// First preimages of the sectors a resize writes, for `rollback_transaction`.
    pub(crate) undo: BTreeMap<u64, Vec<u8>>,
    /// True while one resize owns the undo list. Nested transactions are refused.
    pub(crate) undo_active: bool,
    /// A WAPBL transaction committed or may have committed; rollback is prohibited.
    pub(crate) postcommit: bool,
    /// Sticky write failure: no new mutation may start until recovery.
    pub(crate) write_failed: Option<UfsError>,
}

impl<D: BlockIo> Ufs<D> {
    /// Mount an image. Read-only mounts are the default; `read_only: false` enables the K52
    /// allocator and marks the superblock not-clean before the first modification.
    ///
    /// The superblock is probed at the upstream locations (`SBLOCK_UFS2`, `SBLOCK_UFS1`,
    /// `SBLOCK_FLOPPY`, `SBLOCK_PIGGY`) and validated before any inode is read.
    pub fn mount(mut disk: D, opts: MountOptions) -> Result<Self, UfsError> {
        let mut fs = ffs_vfsops::probe(&mut disk)?;
        if opts.read_only {
            if fs.has_journal() {
                let journal = Journal::from_super(&fs, disk.size_bytes())?
                    .ok_or(UfsError::BadSuperblock("missing WAPBL journal"))?;
                if journal.is_dirty(&mut disk)? {
                    return Err(UfsError::Unsupported("dirty journal on read-only mount"));
                }
            }
            return Ok(Self {
                disk,
                fs,
                clock: None,
                read_only: true,
                cs: Vec::new(),
                dirty_cgs: Vec::new(),
                inodes: InodeCache::default(),
                blocks: BlockCache::default(),
                directory_sectors_read: 0,
                directory_records: 0,
                journal: None,
                sync_staging: false,
                undo: BTreeMap::new(),
                undo_active: false,
                postcommit: false,
                write_failed: None,
            });
        }
        if !fs.ufs2 && fs.old_flags & crate::fs::FS_FLAGS_UPDATED == 0 {
            return Err(UfsError::Unsupported("old UFS1 cylinder groups"));
        }

        let mut journal = Journal::from_super(&fs, disk.size_bytes())?;
        let mut replay_inodes = Vec::new();
        if let Some(active) = journal.as_mut()
            && active.is_dirty(&mut disk)?
        {
            let fs_bytes = fs
                .size
                .checked_mul(u64::from(fs.fsize))
                .ok_or(UfsError::BadSuperblock("filesystem size"))?;
            replay_inodes = active.replay(&mut disk, fs_bytes)?;
            fs = ffs_vfsops::probe(&mut disk)?;
        }

        let cs = ffs_vfsops::load_summaries(&mut disk, &fs)?;
        fs.set_clean_raw(0);
        fs.clear_fmod_raw();
        ffs_vfsops::write_superblock(&mut disk, &fs)?;
        let mut ufs = Self {
            disk,
            fs,
            clock: None,
            read_only: false,
            cs,
            dirty_cgs: Vec::new(),
            inodes: InodeCache::default(),
            blocks: BlockCache::default(),
            directory_sectors_read: 0,
            directory_records: 0,
            journal: None,
            sync_staging: false,
            undo: BTreeMap::new(),
            undo_active: false,
            postcommit: false,
            write_failed: None,
        };
        if let Some(mut active) = journal {
            active.start(&mut ufs.disk)?;
            ufs.fs.set_flags_raw(ufs.fs.flags | crate::fs::FS_DOWAPBL);
            ufs.fs.set_clean_raw(0);
            ufs.fs.clear_fmod_raw();
            ffs_vfsops::write_superblock(&mut ufs.disk, &ufs.fs)?;
            ufs.journal = Some(active);
        }
        if !replay_inodes.is_empty() {
            for (ino, mode) in replay_inodes {
                ufs.reclaim_replayed_inode(ino, mode)?;
            }
            ufs.sync()?;
        }
        Ok(ufs)
    }

    /// Root inode number (always [`UFS_ROOTINO`]).
    pub fn root(&self) -> Ino {
        UFS_ROOTINO
    }

    /// Look up one component in a directory.
    pub fn lookup(&mut self, dir: Ino, name: &[u8]) -> Result<Ino, UfsError> {
        self.lookup_in_dir(dir, name)
    }

    /// Read inode attributes.
    pub fn getattr(&mut self, ino: Ino) -> Result<Attr, UfsError> {
        let inode = self.load_inode(ino)?;
        let kind = inode.file_type()?;
        let rdev = if matches!(kind, FileType::CharDevice | FileType::BlockDevice) {
            inode.rdev
        } else {
            0
        };
        Ok(Attr {
            ino,
            kind,
            mode: inode.mode & 0o7777,
            nlink: inode.nlink,
            uid: inode.uid,
            gid: inode.gid,
            size: inode.size,
            blocks: inode.blocks,
            atime: inode.atime,
            mtime: inode.mtime,
            ctime: inode.ctime,
            rdev,
            r#gen: inode.r#gen,
            flags: inode.flags,
        })
    }

    /// Read a regular file at `offset`; holes read as zeros and EOF is a short read.
    pub fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, UfsError> {
        let inode = self.load_inode(ino)?;
        match inode.file_type()? {
            FileType::Regular => self.read_inode_data(&inode, offset, buf),
            FileType::Directory => Err(UfsError::IsDir),
            _ => Err(UfsError::Invalid),
        }
    }

    /// Iterate a directory from a byte-offset cookie.
    ///
    /// `f` receives each live entry and the cookie to pass to the next call. Returning `false`
    /// stops the iteration.
    pub fn readdir(
        &mut self,
        dir: Ino,
        cookie: u64,
        f: &mut dyn FnMut(&DirEntry, u64) -> bool,
    ) -> Result<(), UfsError> {
        self.readdir_from(dir, cookie, f)
    }

    /// Parent directory of `ino`; the root is its own parent.
    ///
    /// UFS stores no parent pointer, so this scans directories breadth-first from the root. The
    /// visited set keeps a corrupt directory cycle bounded.
    pub fn parent_of(&mut self, ino: Ino) -> Result<Ino, UfsError> {
        let root = self.root();
        if ino == root {
            return Ok(root);
        }
        let mut queue = VecDeque::new();
        let mut visited = BTreeSet::new();
        queue.push_back(root);
        visited.insert(root);
        while let Some(dir) = queue.pop_front() {
            let mut found = None;
            let mut children = Vec::new();
            self.readdir(dir, 0, &mut |entry, _| {
                if entry.name == b"." || entry.name == b".." {
                    return true;
                }
                if entry.ino == ino {
                    found = Some(dir);
                    return false;
                }
                if entry.kind == FileType::Directory {
                    children.push(entry.ino);
                }
                true
            })?;
            if let Some(parent) = found {
                return Ok(parent);
            }
            for child in children {
                if visited.insert(child) {
                    queue.push_back(child);
                }
            }
        }
        Err(UfsError::NotFound)
    }

    /// Read a symlink target into `buf`; truncation is not an error.
    pub fn readlink(&mut self, ino: Ino, buf: &mut [u8]) -> Result<usize, UfsError> {
        let inode = self.load_inode(ino)?;
        self.readlink_inode(&inode, buf)
    }

    /// Filesystem statistics.
    pub fn statfs(&self) -> StatFs {
        ffs_vfsops::statfs(&self.fs)
    }

    /// Supply wall time for file mutations. Standalone image tools keep their deterministic
    /// superblock-based clock when no source is supplied.
    pub fn set_clock(&mut self, clock: fn() -> i64) {
        self.clock = Some(clock);
    }

    /// Smallest budget that accommodates the contiguous-read window.
    pub fn minimum_block_cache_bytes(&self) -> usize {
        BLOCK_CACHE_SIZE * self.fs.bsize as usize
    }

    /// Maximum payload bytes retained by this mount's block cache.
    pub fn block_cache_budget(&self) -> usize {
        self.blocks.capacity * self.fs.bsize as usize
    }

    /// Set the maximum cached block-data bytes for this mount.
    ///
    /// Like NetBSD's buffer-memory budget, this is a caller policy. Allocation remains
    /// lazy and writes keep the existing write-through invalidation. The minimum retains
    /// enough blocks for the bounded contiguous-read window; shrinking evicts oldest data.
    pub fn set_block_cache_budget(&mut self, bytes: usize) -> Result<(), UfsError> {
        let capacity = bytes
            .checked_div(self.fs.bsize as usize)
            .ok_or(UfsError::Invalid)?;
        if capacity < BLOCK_CACHE_SIZE {
            return Err(UfsError::Invalid);
        }
        self.blocks.capacity = capacity;
        if self.blocks.entries.len() > capacity {
            let excess = self.blocks.entries.len() - capacity;
            self.blocks.entries.drain(..excess);
        }
        Ok(())
    }

    /// Current metadata-cache and directory-scan counters.
    pub fn cache_stats(&self) -> CacheStats {
        CacheStats {
            inode_hits: self.inodes.hits,
            inode_misses: self.inodes.misses,
            inode_invalidations: self.inodes.invalidations,
            block_hits: self.blocks.hits,
            block_misses: self.blocks.misses,
            block_invalidations: self.blocks.invalidations,
            directory_sectors_read: self.directory_sectors_read,
            directory_records: self.directory_records,
        }
    }

    /// Zero the metadata-cache and directory-scan counters.
    pub fn reset_cache_stats(&mut self) {
        self.inodes.hits = 0;
        self.inodes.misses = 0;
        self.inodes.invalidations = 0;
        self.blocks.hits = 0;
        self.blocks.misses = 0;
        self.blocks.invalidations = 0;
        self.directory_sectors_read = 0;
        self.directory_records = 0;
    }

    pub(crate) fn count_directory_sector(&mut self) {
        self.directory_sectors_read = self.directory_sectors_read.saturating_add(1);
    }

    pub(crate) fn count_directory_record(&mut self) {
        self.directory_records = self.directory_records.saturating_add(1);
    }

    /// Whether the filesystem was marked clean when mounted.
    ///
    /// A dirty flag is accepted on a read-only mount; this method lets the caller note it.
    pub fn is_clean(&self) -> bool {
        self.fs.is_clean()
    }

    /// Whether this mount is writing through a WAPBL journal.
    pub fn is_journaled(&self) -> bool {
        self.journal.is_some()
    }

    /// Enable WAPBL on a writable mount whose superblock records a journal.
    pub fn enable_journal(&mut self) -> Result<(), UfsError> {
        self.ensure_writable()?;
        if self.journal.is_some() {
            return Ok(());
        }
        let mut active = Journal::from_super(&self.fs, self.disk.size_bytes())?
            .ok_or(UfsError::Unsupported("no journal space in superblock"))?;
        if active.is_dirty(&mut self.disk)? {
            return Err(UfsError::Corrupt("journal is dirty; remount to replay"));
        }
        active.start(&mut self.disk)?;
        self.fs.set_flags_raw(self.fs.flags | crate::fs::FS_DOWAPBL);
        self.fs.set_clean_raw(0);
        self.fs.clear_fmod_raw();
        ffs_vfsops::write_superblock(&mut self.disk, &self.fs)?;
        self.journal = Some(active);
        Ok(())
    }

    /// Stop journaling.  Pending metadata is committed before the flag is cleared.
    pub fn disable_journal(&mut self) -> Result<(), UfsError> {
        self.ensure_writable()?;
        if self.journal.is_some() {
            self.commit_journal()?;
        }
        if self.journal.as_ref().is_some_and(Journal::has_orphans) {
            return Err(UfsError::Unsupported("live orphan requires journal"));
        }
        if let Some(mut active) = self.journal.take() {
            active.active = false;
            self.fs
                .set_flags_raw(self.fs.flags & !crate::fs::FS_DOWAPBL);
            ffs_vfsops::write_superblock(&mut self.disk, &self.fs)?;
        }
        self.disk.flush().map_err(|_| UfsError::Io)
    }

    /// Read from the device, preferring blocks staged in the current transaction.
    pub(crate) fn read_disk_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), UfsError> {
        let Self { disk, journal, .. } = self;
        match journal.as_ref() {
            Some(active) => active.read(disk, offset, buf).map_err(|_| UfsError::Io),
            None => disk.read_at(offset, buf).map_err(|_| UfsError::Io),
        }
    }

    /// Begin one undo-logged resize. Nested transactions are refused.
    pub(crate) fn begin_transaction(&mut self) -> Result<(), UfsError> {
        if self.undo_active {
            return Err(UfsError::Unsupported("nested UFS transaction"));
        }
        self.undo.clear();
        self.postcommit = false;
        self.undo_active = true;
        Ok(())
    }

    /// Record the first preimage of a byte range before it is overwritten.
    ///
    /// Metadata and the single retained-tail fragment are the only ranges a resize writes, so the
    /// undo list is bounded by the touched inode, cylinder-group, summary and indirect sectors,
    /// not by the file length.
    pub(crate) fn record_undo(&mut self, offset: u64, len: usize) -> Result<(), UfsError> {
        if !self.undo_active || len == 0 || self.undo.contains_key(&offset) {
            return Ok(());
        }
        let mut original = vec![0u8; len];
        self.disk
            .read_at(offset, &mut original)
            .map_err(|_| UfsError::Io)?;
        self.undo.insert(offset, original);
        Ok(())
    }

    /// Publish the resize; the undo log is no longer needed.
    pub(crate) fn commit_transaction(&mut self) {
        self.undo.clear();
        self.undo_active = false;
    }

    /// Restore every sector the failed resize overwrote, then invalidate the caches.
    ///
    /// The caller reports the original operation error only after this succeeds; a rollback that
    /// cannot write back its preimages returns the I/O error and leaves the instance failed.
    pub(crate) fn rollback_transaction(&mut self) -> Result<(), UfsError> {
        self.undo_active = false;
        for (offset, original) in core::mem::take(&mut self.undo) {
            self.disk
                .write_at(offset, &original)
                .map_err(|_| UfsError::Io)?;
        }
        self.disk.flush().map_err(|_| UfsError::Io)?;
        if let Some(active) = self.journal.as_mut() {
            active.discard();
        }
        self.fs = ffs_vfsops::probe(&mut self.disk)?;
        self.cs = ffs_vfsops::load_summaries(&mut self.disk, &self.fs)?;
        self.blocks = BlockCache {
            capacity: self.blocks.capacity,
            ..BlockCache::default()
        };
        self.inodes = InodeCache::default();
        self.dirty_cgs.clear();
        Ok(())
    }

    /// Write a metadata block through the journal, or directly when it is off.
    pub(crate) fn write_metadata(&mut self, offset: u64, data: &[u8]) -> Result<(), UfsError> {
        self.ensure_writable()?;
        self.record_undo(offset, data.len())?;
        self.invalidate_blocks(offset, data.len() as u64)?;
        let staging = self.sync_staging;
        if let Some(active) = self.journal.as_ref() {
            let room = if staging {
                active.has_room_full(&[(offset, data.len())])
            } else {
                active.has_room(offset, data.len())
            };
            if !room {
                if staging {
                    return Err(UfsError::NoSpace);
                }
                self.commit_journal()?;
            }
        }
        let Self { disk, journal, .. } = self;
        if let Some(active) = journal.as_mut() {
            active.revoke(offset, data.len() as u64);
            if active.stage(offset, data) {
                return Ok(());
            }
        }
        disk.write_at(offset, data).map_err(|_| UfsError::Io)
    }

    /// Commit the current transaction, including the summary array and all
    /// superblock copies so every committed transaction is self-consistent.
    pub(crate) fn commit_journal(&mut self) -> Result<(), UfsError> {
        if self.journal.is_none() {
            return Ok(());
        }
        self.ensure_writable()?;
        self.fs.cstotal = csum_total(&self.cs);
        self.fs.write_cstotal_raw();
        let mut summary_bytes = vec![0u8; self.fs.cssize as usize];
        for (index, entry) in self.cs.iter().enumerate() {
            let offset = index * 16;
            if let Some(slot) = summary_bytes.get_mut(offset..offset + 16) {
                slot.copy_from_slice(&entry.to_le_bytes());
            }
        }
        let summary_off = u64::from(self.fs.csaddr)
            .checked_mul(u64::from(self.fs.fsize))
            .ok_or(UfsError::BadSuperblock("summary offset"))?;
        let raw = self.fs.raw[..self.fs.sbsize as usize].to_vec();
        let mut backups = Vec::new();
        for cg in 0..self.fs.ncg {
            let frag = self
                .fs
                .cgstart(cg)?
                .checked_add(self.fs.sblkno as u64)
                .ok_or(UfsError::BadSuperblock("superblock backup"))?;
            backups.push(self.fs.frag_offset(frag)?);
        }
        let sblockloc = self.fs.sblockloc;
        if let Some(active) = self.journal.as_ref() {
            let mut additions = vec![(summary_off, summary_bytes.len()), (sblockloc, raw.len())];
            additions.extend(backups.iter().map(|&offset| (offset, raw.len())));
            if !active.has_room_full(&additions) {
                return Err(UfsError::NoSpace);
            }
        }
        let Self { disk, journal, .. } = self;
        let Some(active) = journal.as_mut() else {
            return Ok(());
        };
        let _ = active.stage(summary_off, &summary_bytes);
        let _ = active.stage(sblockloc, &raw);
        for offset in backups {
            let _ = active.stage(offset, &raw);
        }
        let result = active.commit(disk);
        if let Err(error @ (UfsError::PostCommit | UfsError::CommitUncertain)) = result {
            self.postcommit = true;
            self.write_failed = Some(error);
        }
        result
    }

    fn invalidate_blocks(&mut self, offset: u64, len: u64) -> Result<(), UfsError> {
        let end = offset.checked_add(len).ok_or(UfsError::Invalid)?;
        let bsize = u64::from(self.fs.bsize);
        self.blocks.retain(|entry| {
            let start = self.fs.frag_offset(entry.frag).unwrap_or(u64::MAX);
            let block_end = start.saturating_add(bsize);
            block_end <= offset || start >= end
        });
        Ok(())
    }

    /// Write a metadata extent at a fragment address.
    pub(crate) fn write_meta_frags(&mut self, frag: u64, data: &[u8]) -> Result<(), UfsError> {
        let offset = self.fs.frag_offset(frag)?;
        if !data.len().is_multiple_of(DEV_BSIZE) {
            return Err(UfsError::Invalid);
        }
        self.write_metadata(offset, data)
    }

    /// Stage/write the primary superblock and every cylinder-group copy.
    pub(crate) fn stage_superblock(&mut self) -> Result<(), UfsError> {
        let len = self.fs.sbsize as usize;
        if len == 0 || len > self.fs.raw.len() {
            return Err(UfsError::BadSuperblock("bad superblock size"));
        }
        let raw = self.fs.raw[..len].to_vec();
        self.write_metadata(self.fs.sblockloc, &raw)?;
        for cg in 0..self.fs.ncg {
            let frag = self
                .fs
                .cgstart(cg)?
                .checked_add(self.fs.sblkno as u64)
                .ok_or(UfsError::BadSuperblock("superblock backup"))?;
            let offset = self.fs.frag_offset(frag)?;
            self.write_metadata(offset, &raw)?;
        }
        Ok(())
    }

    /// Return the block device.
    pub fn into_inner(self) -> D {
        self.disk
    }

    /// Load and cache one inode.
    pub(crate) fn load_inode(&mut self, ino: Ino) -> Result<Inode, UfsError> {
        if ino < 2 {
            return Err(UfsError::NotFound);
        }
        if let Some(inode) = self.inodes.lookup(ino) {
            return Ok(inode);
        }
        let (fsba, slot) = inode_load::location(&self.fs, ino)?;
        let ufs2 = self.fs.ufs2;
        let bsize = self.fs.bsize;
        let inode_size = self.fs.inode_size();
        let inopb = self.fs.inopb;
        let block = self
            .block_data(fsba)?
            .ok_or(UfsError::Corrupt("inode block is a hole"))?;
        let inode =
            inode_load::decode_from_block(ufs2, bsize, inode_size, inopb, block, slot, ino)?;
        if self.inodes.len() >= INODE_CACHE_SIZE {
            self.inodes.remove(0);
        }
        self.inodes.push(CachedInode {
            ino,
            inode: inode.clone(),
        });
        Ok(inode)
    }

    /// Fetch a filesystem block, using the small write-through cache.
    pub(crate) fn block_data(&mut self, frag: u64) -> Result<Option<&[u8]>, UfsError> {
        if frag == 0 {
            return Ok(None);
        }
        if let Some(index) = self.blocks.find(frag) {
            self.blocks.hits = self.blocks.hits.saturating_add(1);
            return match self.blocks.get(index) {
                Some(entry) => Ok(Some(entry.data.as_slice())),
                None => Err(UfsError::Corrupt("block cache")),
            };
        }
        self.blocks.misses = self.blocks.misses.saturating_add(1);
        let offset = self.fs.frag_offset(frag)?;
        let end = offset
            .checked_add(u64::from(self.fs.bsize))
            .ok_or(UfsError::Corrupt("block offset overflow"))?;
        if end > self.disk.size_bytes() {
            return Err(UfsError::Corrupt("block beyond device"));
        }
        let mut data = self.blocks.refill_buffer(self.fs.bsize as usize);
        self.read_disk_at(offset, &mut data)?;
        self.blocks.push(CachedBlock { frag, data });
        match self.blocks.last() {
            Some(entry) => Ok(Some(entry.data.as_slice())),
            None => Err(UfsError::Corrupt("block cache")),
        }
    }

    /// Map a logical block to a fragment address; `None` is a hole.
    pub(crate) fn bmap(&mut self, ip: &Inode, lbn: u64) -> Result<Option<u64>, UfsError> {
        let plan = ufs_bmap::plan(lbn, self.fs.nindir())?;
        let mut read_pointer = |frag: u64, index: u32| self.read_pointer(frag, index);
        ufs_bmap::follow(ip, plan, &mut read_pointer)
    }

    fn read_pointer(&mut self, frag: u64, index: u32) -> Result<u64, UfsError> {
        let width = self.fs.ptr_size();
        let ufs2 = self.fs.ufs2;
        let data = self
            .block_data(frag)?
            .ok_or(UfsError::Corrupt("indirect block is a hole"))?;
        let offset = (index as usize)
            .checked_mul(width)
            .ok_or(UfsError::Corrupt("pointer offset overflow"))?;
        let bytes = data
            .get(offset..offset + width)
            .ok_or(UfsError::Corrupt("pointer outside indirect block"))?;
        if ufs2 {
            let mut value = [0u8; 8];
            value.copy_from_slice(bytes);
            Ok(u64::from_le_bytes(value))
        } else {
            let mut value = [0u8; 4];
            value.copy_from_slice(bytes);
            Ok(u64::from(u32::from_le_bytes(value)))
        }
    }
}

impl<D: BlockIo> core::fmt::Debug for Ufs<D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Ufs")
            .field("ufs2", &self.fs.ufs2)
            .field("bsize", &self.fs.bsize)
            .field("fsize", &self.fs.fsize)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "ufs_cache_ut.rs"]
mod cache_tests;
