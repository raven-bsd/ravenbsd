// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Private UFS slot for the trusted, single-writer controller owner.
extern crate alloc;

use super::{Error, Slot};
use alloc::{format, string::String};
use raven_abi::{errno::Errno, types::Handle};
use raven_proto_fs::{
    O_CREAT, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_WRONLY, OpenFlags, S_IFDIR, S_IFREG, Stat,
    flags::O_NONBLOCK,
};
use raven_rt::fs;
use raven_scheme::Client;

/// A pre-provisioned 0700 directory under trusted, stable ancestors.
/// The launcher must serialize owners, including during service replacement.
pub struct FileSlot<const N: usize> {
    dir: String,
    path: String,
    stage: String,
}

fn io(_: Errno) -> Error {
    Error::Transport
}

fn check_file(stat: Stat, size: usize) -> Result<(), Error> {
    if stat.uid != 0 || stat.mode != S_IFREG | 0o600 || stat.nlink != 1 {
        return Err(Error::Identity);
    }
    if stat.size != size as u64 {
        return Err(Error::Transport);
    }
    Ok(())
}

impl<const N: usize> FileSlot<N> {
    /// Use an absolute file path chosen by the trusted launcher. Do not
    /// create a missing directory on a possibly unmounted volume.
    pub fn new(dir: &str, name: &str) -> Result<Self, Error> {
        if !matches!(name, "keyboard" | "wlan") {
            return Err(Error::Identity);
        }
        if !dir.starts_with('/') || dir.contains(':') || fs::normalize(dir).map_err(io)? != dir {
            return Err(Error::Identity);
        }
        let slot = Self {
            dir: dir.into(),
            path: format!("{dir}/{name}"),
            stage: format!("{dir}/{name}.new"),
        };
        slot.check_dir()?;
        Ok(slot)
    }

    fn check_dir(&self) -> Result<(), Error> {
        if raven_rt::proc::credentials().map_err(io)?.euid != 0 {
            return Err(Error::Identity);
        }
        let dir = fs::open(&self.dir, O_DIRECTORY | O_NOFOLLOW).map_err(io)?;
        let info = dir.fstat().map_err(io)?;
        if info.uid != 0 || info.mode != S_IFDIR | 0o700 {
            return Err(Error::Identity);
        }
        dir.close().map_err(io)
    }

    fn stage(&self, record: &[u8; N]) -> Result<(), Error> {
        let client = Client::new();
        let flags = OpenFlags::from_linux(O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW)
            .map_err(|_| Error::Transport)?;
        let handle = client
            .open_at(
                Handle::NONE,
                u32::from(flags.to_wire()),
                0o600,
                format!("file:{}", self.stage).as_bytes(),
            )
            .map_err(io)?;
        let written = (|| {
            check_file(client.fstat(handle).map_err(io)?, 0)?;
            if client.write(handle, 0, record).map_err(io)? != record.len() {
                return Err(Error::Transport);
            }
            Ok(())
        })();
        let closed = client.close(handle).map_err(io);
        written.and(closed)?;
        fs::sync().map_err(io)
    }
}

impl<const N: usize> Slot<N> for FileSlot<N> {
    fn read(&self) -> Result<Option<[u8; N]>, Error> {
        self.check_dir()?;
        let mut file = match fs::open(&self.path, O_NOFOLLOW | O_NONBLOCK) {
            Ok(file) => file,
            Err(Errno::ENOENT) => return Ok(None),
            Err(_) => return Err(Error::Transport),
        };
        let mut record = [0; N];
        check_file(file.fstat().map_err(io)?, record.len())?;
        if file.read(&mut record).map_err(io)? != record.len() {
            return Err(Error::Transport);
        }
        file.close().map_err(io)?;
        Ok(Some(record))
    }

    fn insert(&mut self, record: &[u8; N]) -> Result<(), Error> {
        self.check_dir()?;
        // An interrupted write leaves an exclusive staging file for the
        // operator. Never guess whether to promote or discard it on startup.
        self.stage(record)?;
        if self.read()?.is_some() {
            fs::unlink(&self.stage).map_err(io)?;
            return Err(Error::Identity);
        }
        fs::rename(&self.stage, &self.path).map_err(io)?;
        fs::sync().map_err(io)
    }

    fn erase(&mut self) -> Result<(), Error> {
        self.check_dir()?;
        match fs::unlink(&self.path) {
            Ok(()) | Err(Errno::ENOENT) => fs::sync().map_err(io),
            Err(_) => Err(Error::Transport),
        }
    }
}
