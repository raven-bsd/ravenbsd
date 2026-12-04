// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Ported from NetBSD sys/ufs/ufs/ufs_bmap.c (revision
// 36eddebcc36cb0775aa2962005b9c05419a6ff01). The original notice follows.
//
// Copyright (c) 1989, 1991, 1993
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

//! Logical-to-physical block mapping with bounded indirect levels.

use crate::dinode::{Inode, UFS_NDADDR};
use crate::error::UfsError;

/// Largest single device transfer the read path issues.
///
/// NetBSD `sys/sys/param.h`: `#define MAXPHYS (64 * 1024)`.
pub(crate) const MAXPHYS: u64 = 64 * 1024;

/// The indirect path for one logical block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BmapPlan {
    /// A block in `di_db`.
    Direct(usize),
    /// `level` 1, 2 or 3; `indices` holds the per-level pointer indices.
    Indirect { level: u8, indices: [u32; 3] },
}

/// Compute which indirect levels and indices address `lbn`.
pub(crate) fn plan(lbn: u64, nindir: u64) -> Result<BmapPlan, UfsError> {
    if lbn < UFS_NDADDR as u64 {
        return Ok(BmapPlan::Direct(lbn as usize));
    }
    let n = nindir;
    let mut bn = lbn - UFS_NDADDR as u64;
    if bn < n {
        return Ok(BmapPlan::Indirect {
            level: 1,
            indices: [bn as u32, 0, 0],
        });
    }
    bn -= n;
    let n2 = n.checked_mul(n).ok_or(UfsError::Invalid)?;
    if bn < n2 {
        return Ok(BmapPlan::Indirect {
            level: 2,
            indices: [(bn / n) as u32, (bn % n) as u32, 0],
        });
    }
    bn -= n2;
    let n3 = n2.checked_mul(n).ok_or(UfsError::Invalid)?;
    if bn < n3 {
        return Ok(BmapPlan::Indirect {
            level: 3,
            indices: [(bn / n2) as u32, ((bn / n) % n) as u32, (bn % n) as u32],
        });
    }
    Err(UfsError::Invalid)
}

/// Follow a plan through the inode pointers, using `read_ptr` for each indirect block.
///
/// `read_ptr(fragment, index)` returns the pointer stored at `index` in the indirect block at
/// `fragment`; the core validates the block range before calling it.
pub(crate) fn follow<F>(
    ip: &Inode,
    plan: BmapPlan,
    read_ptr: &mut F,
) -> Result<Option<u64>, UfsError>
where
    F: FnMut(u64, u32) -> Result<u64, UfsError>,
{
    match plan {
        BmapPlan::Direct(index) => {
            let value = ip
                .db
                .get(index)
                .copied()
                .ok_or(UfsError::Corrupt("direct block index"))?;
            Ok(nonzero(value))
        }
        BmapPlan::Indirect { level, indices } => {
            let root = *ip
                .ib
                .get((level - 1) as usize)
                .ok_or(UfsError::Corrupt("indirect level"))?;
            if root == 0 {
                return Ok(None);
            }
            let first = read_ptr(root, indices[0])?;
            if first == 0 {
                return Ok(None);
            }
            if level == 1 {
                return Ok(Some(first));
            }
            let second = read_ptr(first, indices[1])?;
            if second == 0 {
                return Ok(None);
            }
            if level == 2 {
                return Ok(Some(second));
            }
            let third = read_ptr(second, indices[2])?;
            Ok(nonzero(third))
        }
    }
}

fn nonzero(value: u64) -> Option<u64> {
    if value == 0 { None } else { Some(value) }
}

/// Additional blocks a read may coalesce after one logical block.
///
/// NetBSD `sys/ufs/ufs/ufs_bmap.c` `ufs_bmaparray`:
/// `maxrun = MAXPHYS / mp->mnt_stat.f_iosize - 1`.
pub(crate) fn max_run(bsize: u32) -> u32 {
    if bsize == 0 {
        return 0;
    }
    u32::try_from((MAXPHYS / u64::from(bsize)).saturating_sub(1)).unwrap_or(u32::MAX)
}

/// Whether `next` directly follows `prev` in one contiguous extent.
///
/// NetBSD `sys/ufs/ufs/ufs_bmap.c` `ufs_issequential`: a hole (`prev == 0`) starts no
/// extent, and the next block must start exactly `seqinc` fragments later.
pub(crate) fn is_sequential(prev: u64, next: u64, seqinc: u64) -> bool {
    prev != 0 && prev.checked_add(seqinc) == Some(next)
}

/// Count the contiguous blocks that follow `lbn` in the same extent.
///
/// NetBSD `ufs_bmaparray` extends `*runp` while the next pointer is sequential and
/// `*runp < maxrun`; a hole or a fragment boundary ends the run. Raven has no cached
/// indirect-buffer handle in this module, so the pointer at each following logical block
/// comes from `frag_at`, which the caller answers through the existing `bmap` walk. The
/// rule, the bound and the stop conditions are the donor's.
pub(crate) fn run_after<F>(
    lbn: u64,
    first: Option<u64>,
    maxrun: u32,
    seqinc: u64,
    mut frag_at: F,
) -> Result<u32, UfsError>
where
    F: FnMut(u64) -> Result<Option<u64>, UfsError>,
{
    let Some(mut previous) = first else {
        return Ok(0);
    };
    let mut run = 0u32;
    while run < maxrun {
        let next_lbn = lbn
            .checked_add(u64::from(run))
            .and_then(|value| value.checked_add(1))
            .ok_or(UfsError::Invalid)?;
        match frag_at(next_lbn)? {
            Some(next) if is_sequential(previous, next, seqinc) => {
                run += 1;
                previous = next;
            }
            _ => break,
        }
    }
    Ok(run)
}

#[cfg(test)]
#[path = "ufs_bmap_ut.rs"]
mod tests;
