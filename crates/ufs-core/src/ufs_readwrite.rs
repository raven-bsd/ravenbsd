// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Ported from NetBSD sys/ufs/ufs/ufs_readwrite.c (revision
// 36eddebcc36cb0775aa2962005b9c05419a6ff01) and the extent/read-ahead rules in
// sys/ufs/ufs/ufs_bmap.c and sys/uvm/uvm_readahead.c. The original notices follow.
//
// Copyright (c) 1993
//	The Regents of the University of California.  All rights reserved.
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
//
// Copyright (c) 2003, 2005, 2009 YAMAMOTO Takashi.  All rights reserved.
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
// THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
// ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
// OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
// HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
// LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
// OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
// SUCH DAMAGE.

//! File and symlink read paths.

use alloc_crate::vec;

use crate::blockio::BlockIo;
use crate::dinode::Inode;
use crate::error::UfsError;
use crate::types::FileType;
use crate::ufs::{CachedBlock, Ufs};
use crate::ufs_bmap;

/// Blocks prefetched after a request that itself covers a whole forward block range.
///
/// Bounded well below the block cache so a prefetch never flushes the metadata a read needs.
const READAHEAD_BLOCKS: u64 = 4;

/// Blocks to read ahead for one request.
///
/// The caller has already required an aligned request covering at least two whole blocks
/// (`read_ahead`); a single block is not evidence of a sequential stream. The window is one
/// contiguous extent (`run + 1` blocks, the donor extent walk) capped by
/// [`READAHEAD_BLOCKS`] and by the blocks left before EOF, so a prefetch can never overrun a
/// hole, a fragment boundary or the file.
fn readahead_blocks(run: u32, remaining_to_eof: u64) -> u32 {
    let window = (u64::from(run) + 1).min(READAHEAD_BLOCKS);
    u32::try_from(window.min(remaining_to_eof)).unwrap_or(0)
}

/// Fragment address of block `index` in a run that starts at `start`.
fn run_frag(start: u64, stride: u64, index: u64) -> Result<u64, UfsError> {
    let step = index.checked_mul(stride).ok_or(UfsError::Invalid)?;
    start.checked_add(step).ok_or(UfsError::Invalid)
}

impl<D: BlockIo> Ufs<D> {
    /// Copy up to `buf.len()` bytes from `ip` at `offset`; holes read as zero.
    pub(crate) fn read_inode_data(
        &mut self,
        ip: &Inode,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, UfsError> {
        if offset >= ip.size || buf.is_empty() {
            return Ok(0);
        }
        let available = usize::try_from(ip.size - offset).unwrap_or(usize::MAX);
        let total = buf.len().min(available);
        let bsize = u64::from(self.fs.bsize);
        let fsize = u64::from(self.fs.fsize);
        if bsize == 0 || fsize == 0 {
            return Err(UfsError::Corrupt("zero block geometry"));
        }
        let block_size = self.fs.bsize as usize;
        let mut done = 0usize;
        while done < total {
            let pos = offset
                .checked_add(done as u64)
                .ok_or(UfsError::Corrupt("read offset overflow"))?;
            let lbn = pos / bsize;
            let block_off = (pos % bsize) as usize;
            let chunk = (total - done).min(block_size - block_off);
            if chunk == 0 {
                break;
            }
            match self.bmap_run(ip, lbn)? {
                None => {
                    for byte in &mut buf[done..done + chunk] {
                        *byte = 0;
                    }
                    done += chunk;
                }
                Some((frag, run)) => {
                    let remaining = total - done;
                    let blocks_needed = (remaining as u64).div_ceil(bsize);
                    let blocks = (u64::from(run) + 1).min(blocks_needed);
                    self.load_block_run(frag, u32::try_from(blocks).unwrap_or(u32::MAX))?;
                    let stride = bsize / fsize;
                    let mut copied = 0usize;
                    let mut offset_in_block = block_off;
                    let mut index = 0u64;
                    while index < blocks && copied < remaining {
                        let block_frag = run_frag(frag, stride, index)?;
                        let data = self
                            .block_data(block_frag)?
                            .ok_or(UfsError::Corrupt("missing mapped block"))?;
                        let take = (block_size - offset_in_block).min(remaining - copied);
                        let src = data
                            .get(offset_in_block..offset_in_block + take)
                            .ok_or(UfsError::Corrupt("block offset"))?;
                        buf[done + copied..done + copied + take].copy_from_slice(src);
                        copied += take;
                        offset_in_block = 0;
                        index += 1;
                    }
                    if copied == 0 {
                        break;
                    }
                    done += copied;
                }
            }
        }
        self.read_ahead(ip, offset, done as u64);
        Ok(done)
    }

    /// Map `lbn` and measure the contiguous extent that follows it.
    ///
    /// The extent rule and bound are NetBSD `ufs_bmap.c` (`is_sequential`, `maxrun`); the
    /// pointer at each following logical block comes from the existing single-block mapper.
    fn bmap_run(&mut self, ip: &Inode, lbn: u64) -> Result<Option<(u64, u32)>, UfsError> {
        let Some(first) = self.bmap(ip, lbn)? else {
            return Ok(None);
        };
        let maxrun = ufs_bmap::max_run(self.fs.bsize);
        let seqinc = u64::from(self.fs.bsize / self.fs.fsize);
        let run =
            ufs_bmap::run_after(lbn, Some(first), maxrun, seqinc, |next| self.bmap(ip, next))?;
        Ok(Some((first, run)))
    }

    /// Read `count` contiguous blocks at `frag` in as few device requests as possible.
    ///
    /// Blocks already cached are skipped, so a run that another caller is reading ahead
    /// costs nothing. Each uncached span becomes one `read_disk_at` request and is inserted
    /// into the write-through block cache under the same capacity bound as `block_data`.
    fn load_block_run(&mut self, frag: u64, count: u32) -> Result<(), UfsError> {
        let count = u64::from(count);
        if count == 0 {
            return Ok(());
        }
        let bsize = u64::from(self.fs.bsize);
        let fsize = u64::from(self.fs.fsize);
        if fsize == 0 || bsize == 0 {
            return Err(UfsError::Corrupt("zero block geometry"));
        }
        let stride = bsize / fsize;
        let mut index = 0u64;
        while index < count {
            if self.blocks.find(run_frag(frag, stride, index)?).is_some() {
                index += 1;
                continue;
            }
            let start = index;
            index += 1;
            while index < count && self.blocks.find(run_frag(frag, stride, index)?).is_none() {
                index += 1;
            }
            let blocks = index - start;
            let offset = self.fs.frag_offset(run_frag(frag, stride, start)?)?;
            let bytes = blocks
                .checked_mul(bsize)
                .ok_or(UfsError::Corrupt("read length overflow"))?;
            let end = offset
                .checked_add(bytes)
                .ok_or(UfsError::Corrupt("read offset overflow"))?;
            if end > self.disk.size_bytes() {
                return Err(UfsError::Corrupt("block beyond device"));
            }
            let len = usize::try_from(bytes).map_err(|_| UfsError::Corrupt("read length"))?;
            if blocks == 1 {
                let block_frag = run_frag(frag, stride, start)?;
                let mut data = self.blocks.refill_buffer(len);
                self.read_disk_at(offset, &mut data)?;
                self.blocks.push(CachedBlock {
                    frag: block_frag,
                    data,
                });
                continue;
            }
            let mut data = vec![0u8; len];
            self.read_disk_at(offset, &mut data)?;
            let block_bytes =
                usize::try_from(bsize).map_err(|_| UfsError::Corrupt("block size"))?;
            for within in 0..blocks {
                let block_frag = run_frag(frag, stride, start + within)?;
                let from = usize::try_from(within)
                    .map_err(|_| UfsError::Corrupt("block index"))?
                    .checked_mul(block_bytes)
                    .ok_or(UfsError::Corrupt("block offset"))?;
                let to = from
                    .checked_add(block_bytes)
                    .ok_or(UfsError::Corrupt("block offset"))?;
                let block = data.get(from..to).ok_or(UfsError::Corrupt("span slice"))?;
                let mut buffer = self.blocks.refill_buffer(block_bytes);
                buffer.copy_from_slice(block);
                self.blocks.push(CachedBlock {
                    frag: block_frag,
                    data: buffer,
                });
            }
        }
        Ok(())
    }

    /// Prefetch one bounded window after a whole-block forward request.
    ///
    /// This is NetBSD `uvm_readahead` `uvm_ra_request`/`ra_startio` reduced to the state
    /// the portable core has: the request itself is the sequential evidence. It only fires
    /// for an aligned request covering at least two whole blocks, only forward, and stops at
    /// EOF, a hole or a fragment boundary. Like `ra_startio`, a read-ahead error stops the
    /// prefetch without failing the caller's already-completed read.
    fn read_ahead(&mut self, ip: &Inode, offset: u64, len: u64) {
        let bsize = u64::from(self.fs.bsize);
        if bsize == 0 || len == 0 || !offset.is_multiple_of(bsize) || !len.is_multiple_of(bsize) {
            return;
        }
        let request_blocks = len / bsize;
        if request_blocks < 2 {
            return;
        }
        let end = match offset.checked_add(len) {
            Some(end) => end,
            None => return,
        };
        if end >= ip.size {
            return;
        }
        let next_lbn = end / bsize;
        let last_lbn = (ip.size - 1) / bsize;
        let remaining = last_lbn.saturating_sub(next_lbn) + 1;
        let Ok(Some((frag, run))) = self.bmap_run(ip, next_lbn) else {
            return;
        };
        let count = readahead_blocks(run, remaining);
        if count > 0 {
            let _ = self.load_block_run(frag, count);
        }
    }

    /// Copy a symlink target into `buf`, returning the number of bytes written.
    pub(crate) fn readlink_inode(&mut self, ip: &Inode, buf: &mut [u8]) -> Result<usize, UfsError> {
        if ip.file_type()? != FileType::Symlink {
            return Err(UfsError::Invalid);
        }
        let total = usize::try_from(ip.size)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        if ip.is_fast_symlink(self.fs.maxsymlinklen) {
            let target = ip.shortlink(self.fs.ufs2)?;
            let n = total.min(target.len());
            buf[..n].copy_from_slice(&target[..n]);
            return Ok(n);
        }
        self.read_inode_data(ip, 0, &mut buf[..total])
    }
}

#[cfg(test)]
#[path = "ufs_readwrite_ut.rs"]
mod tests;
