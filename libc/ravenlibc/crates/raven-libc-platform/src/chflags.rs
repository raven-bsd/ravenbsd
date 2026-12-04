// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `chflags(2)` family.
//!
//! FreeBSD `setfflags` hands the flag word to `VOP_SETATTR`; a filesystem
//! without a flag store returns `EOPNOTSUPP`. Raven's UFS2 and ramfs backends
//! have no flag store, so the platform resolves the target first (preserving
//! `ENOENT`/`ENOTDIR`/`EBADF`) and then reports the same donor result. The
//! implementation lives outside `platform.rs` so it does not overlap S180's
//! FIFO work.

use crate::{Errno, Lock, Platform, SysBackend};

impl<B: SysBackend, L: Lock> Platform<B, L> {
    /// `chflags`: follow the path, then report the unsupported flag store.
    pub fn chflags(&self, path: &[u8], flags: u32) -> Result<(), Errno> {
        let _ = flags;
        let _ = self.stat(path)?;
        Err(Errno::EOPNOTSUPP)
    }

    /// `lchflags`: do not follow a final symlink, then report the unsupported
    /// flag store.
    pub fn lchflags(&self, path: &[u8], flags: u32) -> Result<(), Errno> {
        let _ = flags;
        let _ = self.lstat(path)?;
        Err(Errno::EOPNOTSUPP)
    }

    /// `fchflags`: validate the descriptor, then report the unsupported flag
    /// store. An unopened descriptor is still `EBADF`.
    pub fn fchflags(&self, fd: i32, flags: u32) -> Result<(), Errno> {
        let _ = flags;
        let _ = self.get(fd)?;
        Err(Errno::EOPNOTSUPP)
    }
}
