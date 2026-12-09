// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The `SpawnEnv` of `posix_spawn`'s file-action applier.
//!
//! File actions run in the parent against the live fd table: an `OPEN` really opens the path
//! and records the descriptor, `FCHDIR` checks the descriptor's kind, and the caller closes the
//! temporaries after the child has been started. The inherited descriptors come from the
//! snapshot in [`crate::process::parent_fd_table`]; the same map answers `FCHDIR` for them.

use alloc::vec::Vec;

use raven_libc_platform::OfdKind;
use raven_libc_platform::fd::inherit::kind_byte;
use raven_libc_proc::errors::{EBADF, EINVAL, Errno};
use raven_libc_proc::spawn_model::{FdEntry, OpenedFd, SpawnEnv};

/// The file-action environment of `system()`, which passes no actions.
pub(crate) struct ShellSpawnEnv;

impl SpawnEnv for ShellSpawnEnv {
    fn open(&mut self, _path: &[u8], _oflag: i32, _mode: u32) -> Result<u32, Errno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn is_dir(&mut self, _handle: u32) -> Result<bool, Errno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn close_temp(&mut self, _handle: u32) {}

    fn fd_path(&mut self, _handle: u32) -> Option<Vec<u8>> {
        None
    }
}

/// The `posix_spawn` environment over the parent's live descriptor table.
pub(crate) struct ParentSpawnEnv {
    opened: Vec<OpenedFd>,
    descriptors: Vec<(u32, i32)>,
}

impl ParentSpawnEnv {
    /// Seed the descriptor map with the inherited snapshot.
    pub(crate) fn new(table: &[FdEntry]) -> Self {
        let descriptors = table.iter().map(|entry| (entry.handle, entry.fd)).collect();
        Self {
            opened: Vec::new(),
            descriptors,
        }
    }

    fn fd_for(&self, handle: u32) -> Option<i32> {
        self.descriptors
            .iter()
            .find(|(candidate, _)| *candidate == handle)
            .map(|(_, fd)| *fd)
    }
}

impl SpawnEnv for ParentSpawnEnv {
    fn open(&mut self, path: &[u8], oflag: i32, mode: u32) -> Result<u32, Errno> {
        let flags = u32::try_from(oflag).map_err(|_| EINVAL)?;
        let platform = crate::ffi::platform::global();
        let fd = platform.open(path, flags, mode).map_err(shell_errno)?;
        let reference = match platform.get(fd) {
            Ok(reference) => reference,
            Err(error) => {
                let _ = platform.close(fd);
                return Err(shell_errno(error));
            }
        };
        let opened = OpenedFd {
            fd,
            handle: reference.handle().0,
            kind: kind_byte(reference.kind()),
            status: reference.status(),
            event: if reference.poll_signaled() {
                reference.poll_handle().0
            } else {
                0
            },
        };
        drop(reference);
        self.descriptors.push((opened.handle, opened.fd));
        self.opened.push(opened);
        Ok(opened.handle)
    }

    fn opened(&mut self, handle: u32) -> Option<OpenedFd> {
        self.opened
            .iter()
            .find(|opened| opened.handle == handle)
            .copied()
    }

    fn is_dir(&mut self, handle: u32) -> Result<bool, Errno> {
        let fd = self.fd_for(handle).ok_or(EBADF)?;
        let reference = crate::ffi::platform::global()
            .get(fd)
            .map_err(shell_errno)?;
        Ok(reference.kind() == OfdKind::Dir)
    }

    fn close_temp(&mut self, handle: u32) {
        if let Some(index) = self
            .opened
            .iter()
            .position(|opened| opened.handle == handle)
        {
            let opened = self.opened.swap_remove(index);
            self.descriptors
                .retain(|(candidate, _)| *candidate != handle);
            let _ = crate::ffi::platform::global().close(opened.fd);
        }
    }

    fn fd_path(&mut self, handle: u32) -> Option<Vec<u8>> {
        let fd = self.fd_for(handle)?;
        crate::ffi::platform::global()
            .get(fd)
            .ok()
            .and_then(|reference| reference.path().map(|path| path.to_vec()))
    }
}

/// Convert the platform's native errno into the C errno value the model uses.
fn shell_errno(error: raven_libc_platform::Errno) -> Errno {
    i32::from(error.0)
}
