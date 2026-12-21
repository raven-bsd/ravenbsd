// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// On-disk format ported from NetBSD sys/sys/wapbl_replay.h and
// sys/kern/vfs_wapbl.c (revision 36eddebcc36cb0775aa2962005b9c05419a6ff01).
// The original notices follow.
//
// Copyright (c) 2003, 2006, 2008, 2009 The NetBSD Foundation, Inc.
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

//! WAPBL: write-ahead physical block logging for UFS.
//!
//! The on-disk layout matches NetBSD: a log area starts with two 512-byte
//! commit headers, followed by a circular record region.  Records are a
//! 512-byte header plus (for `BLOCKS`) the block data.  A commit header stores
//! the generation, head and tail offsets; replay applies the newest copy of
//! every logged block, retaining orphan records until journaled cleanup commits.
//!
//! NetBSD currently writes zero in `wc_checksum` and does not verify it.  This
//! implementation uses the same field for an FNV-1a checksum of the record
//! header; a zero checksum is accepted for NetBSD logs and a non-zero one is
//! verified. All committed records are validated before any home write. A
//! malformed committed range is refused, leaving the journal available for
//! diagnosis rather than checkpointing a partial transaction.

use alloc_crate::collections::BTreeMap;
use alloc_crate::vec;
use alloc_crate::vec::Vec;

use crate::blockio::BlockIo;
use crate::error::{IoError, UfsError};
use crate::fs::{
    Superblock, UFS_WAPBL_JOURNALLOC_END_PARTITION, UFS_WAPBL_JOURNALLOC_IN_FILESYSTEM,
};
use crate::types::Ino;

const DEV_BSIZE: u64 = 512;
const LOG_BLOCK: usize = 512;
const CIRC_OFFSET: u64 = 2 * DEV_BSIZE;
const WAPBL_WC_HEADER: u32 = 0x5741_424c;
const WAPBL_WC_INODES: u32 = 1;
const WAPBL_WC_REVOCATIONS: u32 = 2;
const WAPBL_WC_BLOCKS: u32 = 3;
const HEADER_FIXED: usize = 80;
const BLOCK_ENTRIES: usize = (LOG_BLOCK - 16) / 16;
const INODE_ENTRIES: usize = (LOG_BLOCK - 16) / 8;

/// A parsed commit header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JournalHeader {
    pub(crate) checksum: u32,
    pub(crate) generation: u32,
    pub(crate) head: u64,
    pub(crate) tail: u64,
    pub(crate) circ_off: u64,
    pub(crate) circ_size: u64,
    pub(crate) log_bshift: u32,
    pub(crate) fs_bshift: u32,
}

/// One WAPBL log area.
#[derive(Clone, Debug)]
pub(crate) struct Journal {
    pub(crate) start: u64,
    pub(crate) block_size: u32,
    pub(crate) circ_off: u64,
    pub(crate) circ_size: u64,
    pub(crate) head: u64,
    pub(crate) tail: u64,
    pub(crate) generation: u32,
    pub(crate) active: bool,
    pending: BTreeMap<u64, Vec<u8>>,
    inodes: BTreeMap<Ino, u32>,
    /// The orphan snapshot protected by the last durable header.
    committed_inodes: BTreeMap<Ino, u32>,
    /// All home metadata in head..tail has been flushed by this instance.
    checkpointed: bool,
}

impl Journal {
    /// Locate the journal described by the superblock.
    pub(crate) fn from_super(fs: &Superblock, device_size: u64) -> Result<Option<Self>, UfsError> {
        fs.validate_journal_metadata()?;
        if !fs.has_journal() {
            return Ok(None);
        }
        if fs.journal_location != UFS_WAPBL_JOURNALLOC_END_PARTITION
            && fs.journal_location != UFS_WAPBL_JOURNALLOC_IN_FILESYSTEM
        {
            return Err(UfsError::Unsupported("unknown WAPBL journal location"));
        }
        let block_size = u32::try_from(fs.journals[2])
            .map_err(|_| UfsError::BadSuperblock("WAPBL block size"))?;
        if block_size < DEV_BSIZE as u32
            || !block_size.is_power_of_two()
            || !block_size.is_multiple_of(DEV_BSIZE as u32)
        {
            return Err(UfsError::BadSuperblock("bad WAPBL block size"));
        }
        let start = fs.journals[0]
            .checked_mul(u64::from(block_size))
            .ok_or(UfsError::BadSuperblock("WAPBL start"))?;
        let count = fs.journals[1];
        let size = count
            .checked_mul(u64::from(block_size))
            .ok_or(UfsError::BadSuperblock("WAPBL size"))?;
        if count == 0 || size < 2 * DEV_BSIZE || start.checked_add(size).is_none() {
            return Err(UfsError::BadSuperblock("bad WAPBL range"));
        }
        if start + size > device_size {
            return Err(UfsError::BadSuperblock("WAPBL beyond device"));
        }
        let circ_off = CIRC_OFFSET;
        let circ_size = (size - circ_off) & !(DEV_BSIZE - 1);
        if circ_size == 0 {
            return Err(UfsError::BadSuperblock("empty WAPBL journal"));
        }
        Ok(Some(Self {
            start,
            block_size,
            circ_off,
            circ_size,
            head: 0,
            tail: 0,
            generation: 0,
            active: false,
            pending: BTreeMap::new(),
            inodes: BTreeMap::new(),
            committed_inodes: BTreeMap::new(),
            checkpointed: false,
        }))
    }

    /// Whether the log contains committed records.
    pub(crate) fn is_dirty<D: BlockIo>(&self, disk: &mut D) -> Result<bool, UfsError> {
        let header = self
            .read_header(disk)?
            .ok_or(UfsError::Corrupt("invalid WAPBL header"))?;
        self.validate_header(&header)?;
        Ok(header.head != 0 || header.tail != 0)
    }

    /// Load the active commit header and adopt its queue pointers.
    pub(crate) fn open<D: BlockIo>(&mut self, disk: &mut D) -> Result<(), UfsError> {
        let header = self
            .read_header(disk)?
            .ok_or(UfsError::Corrupt("invalid WAPBL header"))?;
        self.validate_header(&header)?;
        self.head = header.head;
        self.tail = header.tail;
        self.generation = header.generation;
        self.circ_off = header.circ_off;
        self.circ_size = header.circ_size;
        self.checkpointed = header.head == 0 && header.tail == 0;
        Ok(())
    }

    /// Activate an existing, validated journal. Only mkfs may initialize a log.
    pub(crate) fn start<D: BlockIo>(&mut self, disk: &mut D) -> Result<(), UfsError> {
        let resume = self.checkpointed;
        let expected = (self.head, self.tail, self.generation);
        self.open(disk)?;
        if (self.head != 0 || self.tail != 0)
            && !(resume && expected == (self.head, self.tail, self.generation))
        {
            return Err(UfsError::Corrupt("WAPBL requires replay before start"));
        }
        self.checkpointed = true;
        self.active = true;
        Ok(())
    }

    /// Stage a metadata block.  Returns `false` when the caller must write it
    /// directly because no journal is active.
    pub(crate) fn stage(&mut self, offset: u64, data: &[u8]) -> bool {
        if !self.active {
            return false;
        }
        self.pending.insert(offset, data.to_vec());
        true
    }

    /// Remove or split staged metadata overlapping a range whose home blocks were freed,
    /// reallocated as data, or superseded by a newer metadata write.
    ///
    /// WAPBL revocations have the same job in a committed log; in the live overlay a freed
    /// block must not keep returning its pre-free directory bytes to a later reader. This is
    /// especially visible while populating a directory that grows across 512-byte blocks.
    pub(crate) fn revoke(
        &mut self,
        offset: u64,
        len: u64,
        mut undo: Option<&mut BTreeMap<u64, Option<Vec<u8>>>>,
    ) {
        if !self.active || len == 0 {
            return;
        }
        let Some(end) = offset.checked_add(len) else {
            return;
        };
        let keys: Vec<u64> = self
            .pending
            .range(..end)
            .filter(|(start, data)| start.saturating_add(data.len() as u64) > offset)
            .map(|(&start, _)| start)
            .collect();
        for key in keys {
            let Some(data) = self.pending.remove(&key) else {
                continue;
            };
            let data_end = key.saturating_add(data.len() as u64);
            if key < offset {
                let keep = (offset - key) as usize;
                if let Some(prefix) = data.get(..keep) {
                    self.pending.insert(key, prefix.to_vec());
                }
            }
            if data_end > end {
                let skip = (end - key) as usize;
                if let Some(suffix) = data.get(skip..) {
                    self.pending.insert(end, suffix.to_vec());
                    if let Some(saved) = undo.as_mut() {
                        saved.entry(end).or_insert(None);
                    }
                }
            }
            if let Some(saved) = undo.as_mut() {
                saved.entry(key).or_insert(Some(data));
            }
        }
    }

    /// Undo one resize without losing unrelated unsynced metadata or
    /// changing the live orphan set.
    pub(crate) fn restore(&mut self, saved: BTreeMap<u64, Option<Vec<u8>>>) {
        for (offset, prior) in saved {
            match prior {
                Some(data) => {
                    self.pending.insert(offset, data);
                }
                None => {
                    self.pending.remove(&offset);
                }
            }
        }
    }

    /// Whether another `len` bytes fit without committing first.
    pub(crate) fn has_room(&self, offset: u64, len: usize) -> bool {
        self.encoded_layout(&[(offset, len)])
            .is_ok_and(|(bytes, _)| bytes <= self.circ_size / 2 && self.has_log_space(bytes))
    }

    /// Room for a whole `sync` transaction; it is not split mid-way.
    pub(crate) fn has_room_full(&self, additions: &[(u64, usize)]) -> bool {
        self.encoded_layout(additions)
            .is_ok_and(|(bytes, _)| self.has_log_space(bytes))
    }

    fn inode_bytes(&self) -> Option<u64> {
        (self.inodes.len() as u64)
            .div_ceil(INODE_ENTRIES as u64)
            .checked_mul(DEV_BSIZE)
    }

    fn used_bytes(&self) -> u64 {
        if self.head == 0 {
            return 0;
        }
        let tail = if self.tail == 0 {
            self.circ_off
        } else {
            self.tail
        };
        if self.head > tail {
            self.head - tail
        } else {
            self.circ_size - (tail - self.head)
        }
    }

    fn has_log_space(&self, bytes: u64) -> bool {
        // NetBSD wl_reserved_bytes: preserve the old orphan list while writing
        // its replacement. Also reserve the compact inode-only checkpoint.
        self.used_bytes()
            .checked_add(bytes)
            .and_then(|total| total.checked_add(self.inode_bytes()?))
            .is_some_and(|total| total <= self.circ_size)
    }

    pub(crate) fn has_orphans(&self) -> bool {
        !self.inodes.is_empty()
    }

    /// NetBSD wapbl_transaction_len: payload plus every block/inode-list header.
    /// Count the prospective overlay, replacing duplicate offsets just as stage
    /// does. The writer uses the same grouping calculation, including Raven's
    /// per-record half-ring bound; there is no fixed "few headers" allowance.
    fn encoded_layout(&self, additions: &[(u64, usize)]) -> Result<(u64, usize), UfsError> {
        let entries = self
            .pending
            .iter()
            .filter(|(offset, _)| !additions.iter().any(|(new, _)| new == *offset))
            .map(|(&offset, data)| (offset, data.len()))
            .chain(
                additions
                    .iter()
                    .enumerate()
                    .filter(|(index, (offset, _))| {
                        !additions[index + 1..]
                            .iter()
                            .any(|(next, _)| next == offset)
                    })
                    .map(|(_, entry)| *entry),
            );
        let mut bytes = 0u64;
        let mut count = 0u64;
        let mut largest = 0u64;
        for (offset, len) in entries {
            if len == 0
                || !len.is_multiple_of(LOG_BLOCK)
                || !offset.is_multiple_of(DEV_BSIZE)
                || offset.checked_add(len as u64).is_none()
            {
                return Err(UfsError::Invalid);
            }
            bytes = bytes.checked_add(len as u64).ok_or(UfsError::NoSpace)?;
            count = count.checked_add(1).ok_or(UfsError::NoSpace)?;
            largest = largest.max(len as u64);
        }
        let per_record = if largest == 0 {
            BLOCK_ENTRIES
        } else {
            let limit = self.circ_size / 2;
            if largest
                .checked_add(DEV_BSIZE)
                .is_none_or(|size| size > limit)
            {
                return Err(UfsError::NoSpace);
            }
            ((limit - DEV_BSIZE) / largest).clamp(1, BLOCK_ENTRIES as u64) as usize
        };
        let headers = count
            .div_ceil(per_record as u64)
            .checked_add((self.inodes.len() as u64).div_ceil(INODE_ENTRIES as u64))
            .and_then(|count| count.checked_mul(DEV_BSIZE))
            .ok_or(UfsError::NoSpace)?;
        Ok((
            bytes.checked_add(headers).ok_or(UfsError::NoSpace)?,
            per_record,
        ))
    }

    pub(crate) fn note_inode(&mut self, ino: Ino, mode: u32) {
        if self.active {
            self.inodes.insert(ino, mode);
        }
    }

    pub(crate) fn forget_inode(&mut self, ino: Ino) {
        self.inodes.remove(&ino);
    }

    /// Drop uncommitted staged metadata after a failed transaction.
    ///
    /// Nothing has reached the home locations before the commit header, so discarding the overlay
    /// restores the last durable state without any disk write.
    #[cfg(test)]
    pub(crate) fn discard(&mut self) {
        self.pending.clear();
        self.inodes.clone_from(&self.committed_inodes);
    }

    /// Read a metadata block, preferring a staged copy.
    pub(crate) fn read<D: BlockIo>(
        &self,
        disk: &mut D,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<(), IoError> {
        disk.read_at(offset, buf)?;
        let end = offset.checked_add(buf.len() as u64).ok_or(IoError)?;
        if let Some((&start, data)) = self.pending.range(..=offset).next_back() {
            copy_overlap(start, data, offset, buf);
        }
        for (&start, data) in self.pending.range(offset.saturating_add(1)..end) {
            copy_overlap(start, data, offset, buf);
        }
        Ok(())
    }

    /// Commit staged metadata and checkpoint home blocks, retaining orphan records.
    pub(crate) fn commit<D: BlockIo>(&mut self, disk: &mut D) -> Result<(), UfsError> {
        if !self.active {
            return Ok(());
        }
        if self.pending.is_empty() && self.inodes == self.committed_inodes {
            return Ok(());
        }
        if !self.has_log_space(self.encoded_layout(&[])?.0) {
            return Err(UfsError::NoSpace);
        }
        for (&offset, data) in &self.pending {
            self.validate_home_extent(
                disk,
                disk.size_bytes(),
                offset / DEV_BSIZE,
                data.len() as u64,
            )?;
        }
        let header = self
            .read_header(disk)?
            .ok_or(UfsError::Corrupt("invalid WAPBL header"))?;
        self.validate_header(&header)?;
        if (header.head != 0 || header.tail != 0)
            && !(self.checkpointed
                && (self.head, self.tail, self.generation)
                    == (header.head, header.tail, header.generation))
        {
            return Err(UfsError::Corrupt("WAPBL requires replay before commit"));
        }
        self.generation = header.generation;
        let mut off = if self.head == 0 {
            self.circ_off
        } else {
            self.head
        };
        let tail = off;
        if self.pending.is_empty() && self.inodes.is_empty() {
            // Only a previously checkpointed orphan obligation is being removed.
            self.write_next_header(disk, 0, 0)
                .map_err(|_| UfsError::CommitUncertain)?;
            self.head = 0;
            self.tail = 0;
            self.committed_inodes.clear();
            return Ok(());
        }
        self.write_block_records(disk, &mut off)?;
        self.write_inode_records(disk, &mut off)?;

        // The log records are only valid after the commit header is on disk.
        disk.flush().map_err(|_| UfsError::Io)?;
        // A failed write/flush does not prove that the commit header is absent.
        // Unlike the donor's kernel panic/recovery path, Raven reports a sticky
        // uncertain/postcommit failure to prohibit rollback and further writes.
        self.write_next_header(disk, off, tail)
            .map_err(|_| UfsError::CommitUncertain)?;
        self.head = off;
        self.tail = tail;
        self.checkpointed = false;

        // The commit header is durable. A checkpoint or log-reset failure from here on is
        // postcommit: the journal will replay the transaction, so the caller must not undo it.
        for (offset, data) in core::mem::take(&mut self.pending) {
            disk.write_at(offset, &data)
                .map_err(|_| UfsError::PostCommit)?;
        }
        disk.flush().map_err(|_| UfsError::PostCommit)?;

        self.checkpointed = true;
        self.checkpoint_inodes(disk)
            .map_err(|_| UfsError::PostCommit)?;
        Ok(())
    }

    /// Replay home blocks and retain the inode list until journaled cleanup commits.
    pub(crate) fn replay<D: BlockIo>(
        &mut self,
        disk: &mut D,
        fs_size_bytes: u64,
    ) -> Result<Vec<(Ino, u32)>, UfsError> {
        let header = self
            .read_header(disk)?
            .ok_or(UfsError::Corrupt("invalid WAPBL header"))?;
        self.validate_header(&header)?;
        self.circ_off = header.circ_off;
        self.circ_size = header.circ_size;
        self.generation = header.generation;
        self.head = header.head;
        self.tail = header.tail;
        // NetBSD wapbl_replay_process_blocks/revocations: one entry per physical
        // sector, so overlapping extents and partial revocations follow log order.
        // Maps remain local until the *whole* committed range has been validated;
        // an error drops them, like the donor's errout/blkhash_clear path.
        let mut blocks: BTreeMap<u64, u64> = BTreeMap::new();
        let mut inodes: BTreeMap<Ino, u32> = BTreeMap::new();
        if header.head == 0 && header.tail == 0 {
            return Ok(Vec::new());
        }
        let mut off = if header.tail == 0 {
            header.circ_off
        } else {
            header.tail
        };
        // Donor space-used semantics: equal nonzero pointers mean a full ring.
        // Raven's older writer used tail=0 for a range beginning at circ_off;
        // continue accepting those logs, including a full wrapped transaction.
        let mut remaining = if header.head > off {
            header.head - off
        } else {
            self.circ_size - (off - header.head)
        };
        while remaining != 0 {
            let mut raw = vec![0u8; LOG_BLOCK];
            self.circ_read(disk, off, &mut raw)?;
            let record_type = read_u32(&raw, 0)?;
            let record_len = read_i32(&raw, 4)?;
            if record_len < LOG_BLOCK as i32
                || !(record_len as usize).is_multiple_of(LOG_BLOCK)
                || record_len as u64 > remaining
            {
                return Err(UfsError::Corrupt("WAPBL committed record length"));
            }
            let record_len = record_len as usize;
            let record_end = circ_advance(off, record_len as u64, self.circ_off, self.circ_size)?;
            match record_type {
                WAPBL_WC_BLOCKS => {
                    let count = read_i32(&raw, 8)?;
                    if count < 0 || count as usize > BLOCK_ENTRIES {
                        return Err(UfsError::Corrupt("WAPBL block count"));
                    }
                    let mut data_off =
                        circ_advance(off, LOG_BLOCK as u64, self.circ_off, self.circ_size)?;
                    let mut data_left = record_len - LOG_BLOCK;
                    for index in 0..count as usize {
                        let base = 16 + index * 16;
                        let daddr = read_u64(&raw, base)?;
                        let dlen = read_i32(&raw, base + 12)?;
                        if dlen <= 0 || !(dlen as usize).is_multiple_of(LOG_BLOCK) {
                            return Err(UfsError::Corrupt("WAPBL block length"));
                        }
                        let dlen = dlen as usize;
                        if dlen > data_left {
                            return Err(UfsError::Corrupt("WAPBL block exceeds record"));
                        }
                        data_left -= dlen;
                        let fs_offset =
                            self.validate_home_extent(disk, fs_size_bytes, daddr, dlen as u64)?;
                        for sector in (0..dlen).step_by(LOG_BLOCK) {
                            blocks.insert(fs_offset + sector as u64, data_off);
                            data_off =
                                circ_advance(data_off, DEV_BSIZE, self.circ_off, self.circ_size)?;
                        }
                    }
                    if data_left != 0 || data_off != record_end {
                        return Err(UfsError::Corrupt("WAPBL block record length mismatch"));
                    }
                }
                WAPBL_WC_REVOCATIONS => {
                    let count = read_i32(&raw, 8)?;
                    if count < 0 || count as usize > BLOCK_ENTRIES || record_len != LOG_BLOCK {
                        return Err(UfsError::Corrupt("WAPBL revocation record"));
                    }
                    for index in 0..count as usize {
                        let base = 16 + index * 16;
                        let daddr = read_u64(&raw, base)?;
                        let dlen = read_i32(&raw, base + 12)?;
                        if dlen <= 0 || !(dlen as usize).is_multiple_of(LOG_BLOCK) {
                            return Err(UfsError::Corrupt("WAPBL revocation length"));
                        }
                        let at =
                            self.validate_home_extent(disk, fs_size_bytes, daddr, dlen as u64)?;
                        // Work proportional to the replay map, not an untrusted
                        // dlen that could otherwise request billions of removals.
                        let end = at + dlen as u64; // checked by validate_home_extent
                        let keys: Vec<u64> = blocks.range(at..end).map(|(&key, _)| key).collect();
                        for key in keys {
                            blocks.remove(&key);
                        }
                    }
                }
                WAPBL_WC_INODES => {
                    let count = read_i32(&raw, 8)?;
                    let clear = read_i32(&raw, 12)?;
                    if count < 0 || count as usize > INODE_ENTRIES || record_len != LOG_BLOCK {
                        return Err(UfsError::Corrupt("WAPBL inode record"));
                    }
                    if clear != 0 {
                        inodes.clear();
                    }
                    for index in 0..count as usize {
                        let base = 16 + index * 8;
                        let ino = read_u32(&raw, base)?;
                        let mode = read_u32(&raw, base + 4)?;
                        if ino >= 2 {
                            inodes.insert(ino, mode);
                        }
                    }
                }
                _ => return Err(UfsError::Corrupt("unknown WAPBL record")),
            }
            remaining -= record_len as u64;
            off = record_end;
        }
        if off != header.head {
            return Err(UfsError::Corrupt("WAPBL committed range mismatch"));
        }
        self.finish_replay(disk, blocks, inodes)
    }

    fn validate_home_extent<D: BlockIo>(
        &self,
        disk: &D,
        fs_size: u64,
        daddr: u64,
        len: u64,
    ) -> Result<u64, UfsError> {
        let start = daddr
            .checked_mul(DEV_BSIZE)
            .ok_or(UfsError::Corrupt("WAPBL block address"))?;
        let end = start
            .checked_add(len)
            .ok_or(UfsError::Corrupt("WAPBL block extent"))?;
        let log_end = self
            .start
            .checked_add(self.circ_off)
            .and_then(|off| off.checked_add(self.circ_size))
            .ok_or(UfsError::Corrupt("WAPBL log extent"))?;
        if end > fs_size || end > disk.size_bytes() || (start < log_end && end > self.start) {
            return Err(UfsError::Corrupt(
                "WAPBL block outside filesystem or inside journal",
            ));
        }
        Ok(start)
    }

    fn finish_replay<D: BlockIo>(
        &mut self,
        disk: &mut D,
        blocks: BTreeMap<u64, u64>,
        inodes: BTreeMap<Ino, u32>,
    ) -> Result<Vec<(Ino, u32)>, UfsError> {
        for (offset, log_off) in blocks {
            let mut data = [0u8; LOG_BLOCK];
            self.circ_read(disk, log_off, &mut data)?;
            disk.write_at(offset, &data).map_err(|_| UfsError::Io)?;
        }
        disk.flush().map_err(|_| UfsError::Io)?;
        self.pending.clear();
        self.inodes = inodes;
        self.checkpointed = true;
        self.checkpoint_inodes(disk)?;
        Ok(self
            .inodes
            .iter()
            .map(|(&ino, &mode)| (ino, mode))
            .collect())
    }

    /// Keep a durable, complete inode snapshot after home metadata is flushed.
    /// This is NetBSD's retained inode tail / start_flush_inodes ordering,
    /// adapted to synchronous checkpoints: append first, flush, then advance
    /// the header; never overwrite the only committed orphan description.
    fn checkpoint_inodes<D: BlockIo>(&mut self, disk: &mut D) -> Result<(), UfsError> {
        let (head, tail) = if self.inodes.is_empty() {
            (0, 0)
        } else {
            if self
                .inode_bytes()
                .and_then(|bytes| self.used_bytes().checked_add(bytes))
                .is_none_or(|total| total > self.circ_size)
            {
                return Err(UfsError::NoSpace);
            }
            let tail = self.head;
            let mut head = tail;
            self.write_inode_records(disk, &mut head)?;
            disk.flush().map_err(|_| UfsError::Io)?;
            (head, tail)
        };
        self.write_next_header(disk, head, tail)?;
        self.head = head;
        self.tail = tail;
        self.committed_inodes.clone_from(&self.inodes);
        Ok(())
    }

    // --- records -----------------------------------------------------------

    fn write_block_records<D: BlockIo>(
        &mut self,
        disk: &mut D,
        off: &mut u64,
    ) -> Result<(), UfsError> {
        let blocks: Vec<(u64, Vec<u8>)> = self
            .pending
            .iter()
            .map(|(offset, data)| (*offset, data.clone()))
            .collect();
        let per_record = self.encoded_layout(&[])?.1;
        for chunk in blocks.chunks(per_record) {
            let mut header = vec![0u8; LOG_BLOCK];
            write_u32(&mut header, 0, WAPBL_WC_BLOCKS)?;
            let total: usize = LOG_BLOCK + chunk.iter().map(|(_, data)| data.len()).sum::<usize>();
            write_i32(
                &mut header,
                4,
                i32::try_from(total).map_err(|_| UfsError::Invalid)?,
            )?;
            write_i32(&mut header, 8, chunk.len() as i32)?;
            for (index, (offset, data)) in chunk.iter().enumerate() {
                let base = 16 + index * 16;
                write_u64(&mut header, base, offset / DEV_BSIZE)?;
                write_i32(
                    &mut header,
                    base + 12,
                    i32::try_from(data.len()).map_err(|_| UfsError::Invalid)?,
                )?;
            }
            self.circ_write(disk, *off, &header)?;
            *off = circ_advance(*off, LOG_BLOCK as u64, self.circ_off, self.circ_size)?;
            for (_, data) in chunk {
                self.circ_write(disk, *off, data)?;
                *off = circ_advance(*off, data.len() as u64, self.circ_off, self.circ_size)?;
            }
        }
        Ok(())
    }

    fn write_inode_records<D: BlockIo>(
        &mut self,
        disk: &mut D,
        off: &mut u64,
    ) -> Result<(), UfsError> {
        if self.inodes.is_empty() {
            return Ok(());
        }
        let inodes: Vec<(Ino, u32)> = self
            .inodes
            .iter()
            .map(|(ino, mode)| (*ino, *mode))
            .collect();
        for (chunk_index, chunk) in inodes.chunks(INODE_ENTRIES).enumerate() {
            let mut header = vec![0u8; LOG_BLOCK];
            write_u32(&mut header, 0, WAPBL_WC_INODES)?;
            write_i32(&mut header, 4, LOG_BLOCK as i32)?;
            write_i32(&mut header, 8, chunk.len() as i32)?;
            write_i32(&mut header, 12, i32::from(chunk_index == 0))?;
            for (index, (ino, mode)) in chunk.iter().enumerate() {
                let base = 16 + index * 8;
                write_u32(&mut header, base, *ino)?;
                write_u32(&mut header, base + 4, *mode)?;
            }
            self.circ_write(disk, *off, &header)?;
            *off = circ_advance(*off, LOG_BLOCK as u64, self.circ_off, self.circ_size)?;
        }
        Ok(())
    }

    fn circ_write<D: BlockIo>(&self, disk: &mut D, off: u64, data: &[u8]) -> Result<(), UfsError> {
        let off = if off == 0 { self.circ_off } else { off };
        let end = self.checked_circ_io(disk, off, data.len())?;
        let first = (end - off) as usize;
        if data.len() > first {
            disk.write_at(self.start + off, &data[..first])
                .map_err(|_| UfsError::Io)?;
            disk.write_at(self.start + self.circ_off, &data[first..])
                .map_err(|_| UfsError::Io)?;
        } else {
            disk.write_at(self.start + off, data)
                .map_err(|_| UfsError::Io)?;
        }
        Ok(())
    }

    fn circ_read<D: BlockIo>(
        &self,
        disk: &mut D,
        off: u64,
        data: &mut [u8],
    ) -> Result<(), UfsError> {
        let off = if off == 0 { self.circ_off } else { off };
        let end = self.checked_circ_io(disk, off, data.len())?;
        let first = (end - off) as usize;
        if data.len() > first {
            disk.read_at(self.start + off, &mut data[..first])
                .map_err(|_| UfsError::Io)?;
            disk.read_at(self.start + self.circ_off, &mut data[first..])
                .map_err(|_| UfsError::Io)?;
        } else {
            disk.read_at(self.start + off, data)
                .map_err(|_| UfsError::Io)?;
        }
        Ok(())
    }

    fn checked_circ_io<D: BlockIo>(&self, disk: &D, off: u64, len: usize) -> Result<u64, UfsError> {
        let end = self
            .circ_off
            .checked_add(self.circ_size)
            .ok_or(UfsError::Corrupt("WAPBL circular extent"))?;
        let disk_end = self
            .start
            .checked_add(end)
            .ok_or(UfsError::Corrupt("WAPBL device extent"))?;
        if self.circ_size == 0
            || off < self.circ_off
            || off >= end
            || len as u64 > self.circ_size
            || disk_end > disk.size_bytes()
        {
            return Err(UfsError::Corrupt("WAPBL circular I/O range"));
        }
        Ok(end)
    }

    fn read_header<D: BlockIo>(&self, disk: &mut D) -> Result<Option<JournalHeader>, UfsError> {
        let mut first = vec![0u8; LOG_BLOCK];
        let mut second = vec![0u8; LOG_BLOCK];
        let second_off = self
            .start
            .checked_add(DEV_BSIZE)
            .ok_or(UfsError::Corrupt("WAPBL header offset"))?;
        disk.read_at(self.start, &mut first)
            .map_err(|_| UfsError::Io)?;
        disk.read_at(second_off, &mut second)
            .map_err(|_| UfsError::Io)?;
        let a = parse_header(&first, self.block_size)?;
        let b = parse_header(&second, self.block_size)?;
        Ok(match (a, b) {
            (Some(a), Some(b)) => {
                if b.generation > a.generation {
                    Some(b)
                } else {
                    Some(a)
                }
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        })
    }

    fn validate_header(&self, header: &JournalHeader) -> Result<(), UfsError> {
        let end = header
            .circ_off
            .checked_add(header.circ_size)
            .ok_or(UfsError::Corrupt("WAPBL circular extent"))?;
        let available_end = self
            .circ_off
            .checked_add(self.circ_size)
            .ok_or(UfsError::Corrupt("WAPBL available extent"))?;
        if header.log_bshift != self.block_size.trailing_zeros()
            || header.fs_bshift != DEV_BSIZE.trailing_zeros()
            || header.circ_off != CIRC_OFFSET
            || header.circ_size == 0
            || !header.circ_size.is_multiple_of(DEV_BSIZE)
            || end > available_end
            || self.start.checked_add(end).is_none()
        {
            return Err(UfsError::Corrupt("bad WAPBL geometry"));
        }
        if header.tail != 0 && header.head == 0 {
            return Err(UfsError::Corrupt("WAPBL head/tail mismatch"));
        }
        if header.head != 0
            && (header.head < header.circ_off
                || header.head >= end
                || !header.head.is_multiple_of(DEV_BSIZE))
        {
            return Err(UfsError::Corrupt("bad WAPBL head"));
        }
        if header.tail != 0
            && (header.tail < header.circ_off
                || header.tail >= end
                || !header.tail.is_multiple_of(DEV_BSIZE))
        {
            return Err(UfsError::Corrupt("bad WAPBL tail"));
        }
        Ok(())
    }

    fn make_header(&self, head: u64, tail: u64) -> JournalHeader {
        JournalHeader {
            checksum: 0,
            generation: self.generation,
            head,
            tail,
            circ_off: self.circ_off,
            circ_size: self.circ_size,
            log_bshift: self.block_size.trailing_zeros(),
            fs_bshift: DEV_BSIZE.trailing_zeros(),
        }
    }

    fn write_header<D: BlockIo>(
        &self,
        disk: &mut D,
        header: &JournalHeader,
    ) -> Result<(), UfsError> {
        let mut raw = vec![0u8; LOG_BLOCK];
        encode_header(&mut raw, header)?;
        let slot = u64::from(header.generation % 2) * DEV_BSIZE;
        disk.write_at(self.start + slot, &raw)
            .map_err(|_| UfsError::Io)
    }

    /// Port of NetBSD wapbl_write_commit's duplicate at generation rollover.
    /// Generation zero replaces one stale high-generation slot; generation one
    /// then replaces the other. Home writes may begin only after both flushes.
    /// A cut between them still selects the old header, before any checkpoint.
    fn write_next_header<D: BlockIo>(
        &mut self,
        disk: &mut D,
        head: u64,
        tail: u64,
    ) -> Result<(), UfsError> {
        self.generation = self.generation.wrapping_add(1);
        self.write_header(disk, &self.make_header(head, tail))?;
        disk.flush().map_err(|_| UfsError::Io)?;
        if self.generation == 0 {
            self.generation = 1;
            self.write_header(disk, &self.make_header(head, tail))?;
            disk.flush().map_err(|_| UfsError::Io)?;
        }
        Ok(())
    }
}

/// Write an empty WAPBL log header at `start` for a freshly formatted image.
pub(crate) fn format_log<D: BlockIo>(
    disk: &mut D,
    start: u64,
    size: u64,
    block_size: u32,
) -> Result<(), UfsError> {
    if size < 2 * DEV_BSIZE || block_size < DEV_BSIZE as u32 {
        return Err(UfsError::Invalid);
    }
    let circ_off = CIRC_OFFSET;
    let circ_size = (size - circ_off) & !(DEV_BSIZE - 1);
    let mut journal = Journal {
        start,
        block_size,
        circ_off,
        circ_size,
        head: 0,
        tail: 0,
        generation: 0,
        active: false,
        pending: BTreeMap::new(),
        inodes: BTreeMap::new(),
        committed_inodes: BTreeMap::new(),
        checkpointed: false,
    };
    let header = journal.make_header(0, 0);
    journal.write_header(disk, &header)?;
    journal.generation = 1;
    let header = journal.make_header(0, 0);
    journal.write_header(disk, &header)?;
    disk.flush().map_err(|_| UfsError::Io)
}

// --- record encoding -------------------------------------------------------

fn parse_header(raw: &[u8], block_size: u32) -> Result<Option<JournalHeader>, UfsError> {
    if read_u32(raw, 0)? != WAPBL_WC_HEADER {
        return Ok(None);
    }
    let len = read_i32(raw, 4)?;
    if len != block_size as i32 {
        return Ok(None);
    }
    let checksum = read_u32(raw, 8)?;
    if checksum != 0 && checksum != header_checksum(raw) {
        return Ok(None);
    }
    let header = JournalHeader {
        checksum,
        generation: read_u32(raw, 12)?,
        head: u64::try_from(read_i64(raw, 48)?).map_err(|_| UfsError::Corrupt("WAPBL head"))?,
        tail: u64::try_from(read_i64(raw, 56)?).map_err(|_| UfsError::Corrupt("WAPBL tail"))?,
        circ_off: u64::try_from(read_i64(raw, 64)?)
            .map_err(|_| UfsError::Corrupt("WAPBL circ offset"))?,
        circ_size: u64::try_from(read_i64(raw, 72)?)
            .map_err(|_| UfsError::Corrupt("WAPBL circ size"))?,
        log_bshift: read_u32(raw, 40)?,
        fs_bshift: read_u32(raw, 44)?,
    };
    Ok(Some(header))
}

fn encode_header(raw: &mut [u8], header: &JournalHeader) -> Result<(), UfsError> {
    write_u32(raw, 0, WAPBL_WC_HEADER)?;
    write_i32(raw, 4, LOG_BLOCK as i32)?;
    write_u32(raw, 8, 0)?;
    write_u32(raw, 12, header.generation)?;
    write_u64(raw, 24, 0)?;
    write_u32(raw, 32, 0)?;
    write_u32(raw, 36, 1)?;
    write_u32(raw, 40, header.log_bshift)?;
    write_u32(raw, 44, header.fs_bshift)?;
    write_i64(
        raw,
        48,
        i64::try_from(header.head).map_err(|_| UfsError::Invalid)?,
    )?;
    write_i64(
        raw,
        56,
        i64::try_from(header.tail).map_err(|_| UfsError::Invalid)?,
    )?;
    write_i64(
        raw,
        64,
        i64::try_from(header.circ_off).map_err(|_| UfsError::Invalid)?,
    )?;
    write_i64(
        raw,
        72,
        i64::try_from(header.circ_size).map_err(|_| UfsError::Invalid)?,
    )?;
    let checksum = header_checksum(raw);
    write_u32(raw, 8, checksum)?;
    Ok(())
}

fn header_checksum(raw: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for (index, byte) in raw.iter().take(HEADER_FIXED.min(raw.len())).enumerate() {
        if (8..12).contains(&index) {
            continue;
        }
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn copy_overlap(start: u64, data: &[u8], offset: u64, buf: &mut [u8]) {
    let src_end = start + data.len() as u64;
    let dst_end = offset + buf.len() as u64;
    let from = start.max(offset);
    let to = src_end.min(dst_end);
    if from >= to {
        return;
    }
    let src = (from - start) as usize;
    let dst = (from - offset) as usize;
    let len = (to - from) as usize;
    if let (Some(src), Some(dst)) = (data.get(src..src + len), buf.get_mut(dst..dst + len)) {
        dst.copy_from_slice(src);
    }
}

fn circ_advance(off: u64, delta: u64, circ_off: u64, circ_size: u64) -> Result<u64, UfsError> {
    let base = if off == 0 { circ_off } else { off };
    let end = circ_off
        .checked_add(circ_size)
        .ok_or(UfsError::Corrupt("WAPBL circular extent"))?;
    if circ_size == 0 || delta > circ_size || base < circ_off || base >= end {
        return Err(UfsError::Corrupt("WAPBL circular advance range"));
    }
    // Subtract before adding, avoiding overflow even for valid large rings.
    let until_end = end - base;
    Ok(if delta >= until_end {
        circ_off + (delta - until_end)
    } else {
        base + delta
    })
}

fn read_u32(data: &[u8], off: usize) -> Result<u32, UfsError> {
    let bytes = data
        .get(off..off + 4)
        .ok_or(UfsError::Corrupt("short WAPBL field"))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_i32(data: &[u8], off: usize) -> Result<i32, UfsError> {
    Ok(read_u32(data, off)? as i32)
}

fn read_u64(data: &[u8], off: usize) -> Result<u64, UfsError> {
    let bytes = data
        .get(off..off + 8)
        .ok_or(UfsError::Corrupt("short WAPBL field"))?;
    let mut value = [0u8; 8];
    value.copy_from_slice(bytes);
    Ok(u64::from_le_bytes(value))
}

fn read_i64(data: &[u8], off: usize) -> Result<i64, UfsError> {
    Ok(read_u64(data, off)? as i64)
}

fn write_u32(data: &mut [u8], off: usize, value: u32) -> Result<(), UfsError> {
    let dst = data
        .get_mut(off..off + 4)
        .ok_or(UfsError::Corrupt("short WAPBL field"))?;
    dst.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn write_i32(data: &mut [u8], off: usize, value: i32) -> Result<(), UfsError> {
    write_u32(data, off, value as u32)
}

fn write_u64(data: &mut [u8], off: usize, value: u64) -> Result<(), UfsError> {
    let dst = data
        .get_mut(off..off + 8)
        .ok_or(UfsError::Corrupt("short WAPBL field"))?;
    dst.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn write_i64(data: &mut [u8], off: usize, value: i64) -> Result<(), UfsError> {
    write_u64(data, off, value as u64)
}

#[cfg(test)]
#[path = "wapbl_replay_ut.rs"]
mod replay_tests;

#[cfg(test)]
#[path = "wapbl_commit_ut.rs"]
mod commit_tests;

#[cfg(test)]
#[path = "wapbl_inode_ut.rs"]
mod inode_tests;

#[cfg(test)]
#[path = "wapbl_ut.rs"]
mod tests;
