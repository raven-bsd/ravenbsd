// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Read-only `/proc` server state: open-file bookkeeping, directory streaming and the
//! `CALL`/`LSTAT` path lookup `vfsd` needs to walk into the mount.
//!
//! The crate is pure: every kernel fact arrives through [`Kernel`], so the open/read/stat
//! behaviour is unit-tested without a running kernel.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use raven_abi::errno::Errno;
use raven_abi::observe::{CpuStats, IoStats, ProcessStats, SystemStats};
use raven_abi::types::Handle;
use raven_proto_fs::{Call, CallRequest, CallResponse, OpenFlags, S_IFDIR, S_IFREG, Stat};
use raven_proto_procfs::{self as model, Kind, PidInfo, Request, SystemFile};

/// The kernel facts one procfs server needs.
pub trait Kernel {
    /// The pid of the process that submitted the live request `request`.
    ///
    /// # Errors
    /// The kernel errno for a request that is already answered or not served by the caller.
    fn request_pid(&self, request: Handle) -> Result<u32, Errno>;

    /// The identity snapshot for `pid`.
    ///
    /// # Errors
    /// `ESRCH` when no live process has that pid.
    fn pid_info(&self, pid: u32) -> Result<PidInfo, Errno>;
    /// Enumerate process IDs in ascending order.
    fn pids(&self) -> Result<Vec<u32>, Errno>;
    /// Resource counters, or `ENOSYS` for an identity-only process source.
    fn process_stats(&self, pid: u32) -> Result<ProcessStats, Errno>;
    /// Global memory and clock counters.
    fn system_stats(&self) -> Result<SystemStats, Errno>;
    /// Timer-sampled CPU usage.
    fn cpu_stats(&self) -> Result<Vec<CpuStats>, Errno>;
    /// Logical I/O and application network payload counters.
    fn io_stats(&self, pid: u32) -> Result<IoStats, Errno>;
    /// Read network interface frame counters.
    fn interfaces(&self) -> Result<Vec<model::InterfaceStats>, Errno>;
}

/// One open `/proc` object.
struct OpenFile {
    /// The resolved node (a `self` path already carries the caller pid).
    node: Node,
    /// Rendered content, built on first read.
    data: Option<Vec<u8>>,
    /// Byte cursor into [`Self::data`].
    cursor: usize,
}

/// A resolved server node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    /// The `/proc` directory.
    Root,
    /// System-wide metrics.
    System(SystemFile),
    Net,
    NetDev,
    /// `/proc/<pid>`.
    Dir(u32),
    /// `/proc/<pid>/stat` or `/proc/<pid>/status`.
    File(u32, Kind),
}

/// The read-only procfs server.
pub struct ProcFs<K: Kernel> {
    kernel: K,
    files: BTreeMap<u64, OpenFile>,
    next: u64,
}

impl<K: Kernel> ProcFs<K> {
    /// Wrap one kernel source.
    #[must_use]
    pub fn new(kernel: K) -> Self {
        Self {
            kernel,
            files: BTreeMap::new(),
            next: 1,
        }
    }

    /// Open one mount-relative path as the caller of `request`.
    ///
    /// Writes, creates and truncations are refused with `EROFS`: the mount is read-only.
    ///
    /// # Errors
    /// `ENOENT` for a path outside the contracted surface or an exited pid, `EROFS` for a write.
    pub fn open(&mut self, path: &str, flags: OpenFlags, request: Handle) -> Result<u64, Errno> {
        if flags.writable() || flags.create() || flags.truncate() {
            return Err(Errno::EROFS);
        }
        let node = self.resolve(path, request)?;
        self.require(node)?;
        let id = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        self.files.insert(
            id,
            OpenFile {
                node,
                data: None,
                cursor: 0,
            },
        );
        Ok(id)
    }

    /// Read from one open object into `buffer`, advancing its cursor.
    ///
    /// # Errors
    /// `EBADF` for an unknown file id.
    pub fn read(&mut self, file: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        let cursor = self.files.get(&file).ok_or(Errno::EBADF)?.cursor;
        let length = self.fill(file, cursor, buffer)?;
        if let Some(open) = self.files.get_mut(&file) {
            open.cursor += length;
        }
        Ok(length)
    }

    /// Positional read that does not move the open-file cursor.
    ///
    /// # Errors
    /// `EBADF` for an unknown file id.
    pub fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        let cursor = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        self.fill(file, cursor, buffer)
    }

    /// Set one open object's cursor.
    ///
    /// # Errors
    /// `EBADF` for an unknown file id, `EINVAL` for an unknown whence or a negative result.
    pub fn seek(&mut self, file: u64, offset: i64, whence: u32) -> Result<u64, Errno> {
        const SEEK_SET: u32 = 0;
        const SEEK_CUR: u32 = 1;
        const SEEK_END: u32 = 2;
        self.ensure(file)?;
        let current = self.files.get(&file).ok_or(Errno::EBADF)?.cursor;
        let size = self
            .files
            .get(&file)
            .ok_or(Errno::EBADF)?
            .data
            .as_ref()
            .map_or(0, Vec::len);
        let base = match whence {
            SEEK_SET => 0i64,
            SEEK_CUR => i64::try_from(current).map_err(|_| Errno::EOVERFLOW)?,
            SEEK_END => i64::try_from(size).map_err(|_| Errno::EOVERFLOW)?,
            _ => return Err(Errno::EINVAL),
        };
        let next = base.checked_add(offset).ok_or(Errno::EINVAL)?;
        let next = usize::try_from(next).map_err(|_| Errno::EINVAL)?;
        if let Some(open) = self.files.get_mut(&file) {
            open.cursor = next;
        }
        Ok(next as u64)
    }

    fn ensure(&mut self, file: u64) -> Result<(), Errno> {
        if !self.files.contains_key(&file) {
            return Err(Errno::EBADF);
        }
        if self
            .files
            .get(&file)
            .is_some_and(|open| open.data.is_none())
        {
            let node = self.files.get(&file).ok_or(Errno::EBADF)?.node;
            let data = self.render(node)?;
            if let Some(open) = self.files.get_mut(&file) {
                open.data = Some(data);
            }
        }
        Ok(())
    }

    fn fill(&mut self, file: u64, cursor: usize, buffer: &mut [u8]) -> Result<usize, Errno> {
        self.ensure(file)?;
        let remaining = {
            let open = self.files.get(&file).ok_or(Errno::EBADF)?;
            let data = open.data.as_ref().ok_or(Errno::EIO)?;
            data.get(cursor..).unwrap_or(&[])
        };
        let length = remaining.len().min(buffer.len());
        let target = buffer.get_mut(..length).ok_or(Errno::EINVAL)?;
        target.copy_from_slice(remaining.get(..length).ok_or(Errno::EIO)?);
        Ok(length)
    }

    /// Release one open object.
    ///
    /// # Errors
    /// `EBADF` for an unknown file id.
    pub fn close(&mut self, file: u64) -> Result<(), Errno> {
        self.files.remove(&file).map(|_| ()).ok_or(Errno::EBADF)
    }

    /// The metadata for one open object.
    ///
    /// # Errors
    /// `EBADF` for an unknown file id, `ESRCH` when the target process exited.
    pub fn fstat(&self, file: u64) -> Result<Stat, Errno> {
        let node = self.files.get(&file).ok_or(Errno::EBADF)?.node;
        self.stat(node)
    }

    /// Answer one S11 `CALL` request.
    ///
    /// `vfsd` walks a mount with `Lstat`; every other call on a read-only procfs is refused.
    ///
    /// # Errors
    /// `EBADF` for an unknown file id, `EPROTO` for an undecodable request.
    pub fn call(
        &self,
        file: u64,
        request: &[u8],
        response: &mut [u8],
        ctx_request: Handle,
    ) -> Result<usize, Errno> {
        if !self.files.contains_key(&file) {
            return Err(Errno::EBADF);
        }
        let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
        match decoded.call {
            Call::Lstat { path } => {
                let path = core::str::from_utf8(path).map_err(|_| Errno::EINVAL)?;
                let node = match self.resolve(path, ctx_request) {
                    Ok(node) => node,
                    Err(error) => return self.status(response, Err(error)),
                };
                match self.stat(node) {
                    Ok(stat) => {
                        let reply = CallResponse::Stat { status: 0, stat };
                        reply.encode(response).map_err(|_| Errno::EPROTO)
                    }
                    Err(error) => self.status(response, Err(error)),
                }
            }
            _ => self.status(response, Err(Errno::EROFS)),
        }
    }

    fn status(&self, response: &mut [u8], result: Result<(), Errno>) -> Result<usize, Errno> {
        let status = match result {
            Ok(()) => 0,
            Err(error) => -(error.0 as i32),
        };
        CallResponse::Status(status)
            .encode(response)
            .map_err(|_| Errno::EPROTO)
    }

    fn resolve(&self, path: &str, request: Handle) -> Result<Node, Errno> {
        let Some(parsed) = model::parse(path) else {
            return Err(Errno::ENOENT);
        };
        let node = match parsed {
            Request::Root => Node::Root,
            Request::System(kind) => Node::System(kind),
            Request::Net => Node::Net,
            Request::NetDev => Node::NetDev,
            Request::PidDir(pid) => Node::Dir(pid),
            Request::PidFile(pid, kind) => Node::File(pid, kind),
            Request::SelfDir => Node::Dir(self.kernel.request_pid(request)?),
            Request::SelfFile(kind) => Node::File(self.kernel.request_pid(request)?, kind),
        };
        Ok(node)
    }

    fn require(&self, node: Node) -> Result<(), Errno> {
        match node {
            Node::Root | Node::System(_) | Node::Net | Node::NetDev => Ok(()),
            Node::Dir(pid) | Node::File(pid, _) => self.pid(pid).map(|_| ()),
        }
    }

    fn pid(&self, pid: u32) -> Result<PidInfo, Errno> {
        self.kernel.pid_info(pid).map_err(|error| {
            if error == Errno::ESRCH {
                Errno::ENOENT
            } else {
                error
            }
        })
    }

    fn stat(&self, node: Node) -> Result<Stat, Errno> {
        match node {
            Node::Root => Ok(Stat {
                ino: model::SELF_INO,
                mode: S_IFDIR | 0o555,
                nlink: 2,
                ..Stat::default()
            }),
            Node::System(kind) => Ok(Stat {
                ino: kind.inode(),
                mode: S_IFREG | 0o444,
                nlink: 1,
                ..Stat::default()
            }),
            Node::Net => Ok(Stat {
                ino: model::NET_INO,
                mode: S_IFDIR | 0o555,
                nlink: 2,
                ..Stat::default()
            }),
            Node::NetDev => Ok(Stat {
                ino: model::NET_DEV_INO,
                mode: S_IFREG | 0o444,
                nlink: 1,
                ..Stat::default()
            }),
            Node::Dir(pid) => {
                let info = self.pid(pid)?;
                Ok(Stat {
                    ino: u64::from(pid),
                    mode: S_IFDIR | 0o555,
                    nlink: 2,
                    uid: info.uid,
                    gid: info.gid,
                    ..Stat::default()
                })
            }
            Node::File(pid, kind) => {
                let info = self.pid(pid)?;
                Ok(Stat {
                    ino: model::pid_file_inode(pid, kind),
                    mode: S_IFREG | 0o444,
                    nlink: 1,
                    uid: info.uid,
                    gid: info.gid,
                    ..Stat::default() // Generated files are sampled at read, not during lookup.
                })
            }
        }
    }

    fn render(&self, node: Node) -> Result<Vec<u8>, Errno> {
        match node {
            Node::Root => Ok(model::root_directory(&self.kernel.pids()?)),
            Node::Net => Ok(model::net_directory()),
            Node::NetDev => Ok(model::net_dev_text(&self.kernel.interfaces()?)),
            Node::System(kind) => match kind {
                SystemFile::MemInfo => Ok(model::meminfo_text(&self.kernel.system_stats()?)),
                SystemFile::Stat => {
                    let stats = self.kernel.system_stats()?;
                    Ok(model::cpu_stat_text(&self.kernel.cpu_stats()?, &stats))
                }
                SystemFile::Uptime => {
                    let stats = self.kernel.system_stats()?;
                    Ok(model::uptime_text(&self.kernel.cpu_stats()?, &stats))
                }
                SystemFile::LoadAvg => Ok(model::loadavg_text(&self.kernel.system_stats()?)),
                SystemFile::Processes => self.processes(String::new()),
                SystemFile::SnapshotV1 => self.snapshot(),
            },
            Node::Dir(pid) => {
                let _ = self.pid(pid)?;
                Ok(model::pid_directory(u64::from(pid)))
            }
            Node::File(pid, kind) => self.pid_text(self.pid(pid)?, kind),
        }
    }

    fn snapshot(&self) -> Result<Vec<u8>, Errno> {
        let system = self.kernel.system_stats().ok();
        let cpus = self.kernel.cpu_stats().ok();
        let both = system.as_ref().zip(cpus.as_deref());
        let mut data = String::new();
        let mut section = |bytes: Option<Vec<u8>>| -> Result<(), Errno> {
            if let Some(bytes) = bytes {
                let text = core::str::from_utf8(&bytes).map_err(|_| Errno::EIO)?;
                if text.contains('\0') {
                    return Err(Errno::EIO);
                }
                data.push_str(text);
            }
            data.push('\0');
            Ok(())
        };
        section(both.map(|(s, c)| model::cpu_stat_text(c, s)))?;
        section(system.as_ref().map(model::meminfo_text))?;
        section(system.as_ref().map(model::loadavg_text))?;
        section(both.map(|(s, c)| model::uptime_text(c, s)))?;
        section(
            self.kernel
                .interfaces()
                .ok()
                .map(|net| model::net_dev_text(&net)),
        )?;
        self.processes(data)
    }

    fn processes(&self, mut data: String) -> Result<Vec<u8>, Errno> {
        for pid in self.kernel.pids()? {
            let info = match self.pid(pid) {
                Ok(info) => info,
                Err(Errno::ENOENT) => continue,
                Err(error) => return Err(error),
            };
            let stats = match self.kernel.process_stats(pid) {
                Ok(stats) => stats,
                Err(Errno::ESRCH | Errno::ENOSYS) => continue,
                Err(error) => return Err(error),
            };
            // Hold one row (including full-width counters) without a temporary
            // allocation per PID. The server keeps this buffer only until close.
            data.try_reserve(640).map_err(|_| Errno::ENOMEM)?;
            info.append_stat(&mut data, &stats);
            data.pop();
            data.push('\t');
            if let Ok(io) = self.kernel.io_stats(pid) {
                let _ = write!(
                    data,
                    "{} {} {} {}",
                    io.read_bytes, io.write_bytes, io.net_rx_bytes, io.net_tx_bytes
                );
            }
            data.push('\n');
        }
        Ok(data.into_bytes())
    }

    fn pid_text(&self, info: PidInfo, kind: Kind) -> Result<Vec<u8>, Errno> {
        if kind == Kind::Io {
            return self
                .kernel
                .io_stats(info.pid)
                .map(|stats| model::io_text(&stats))
                .map_err(|error| {
                    if error == Errno::ESRCH {
                        Errno::ENOENT
                    } else {
                        error
                    }
                });
        }
        match (kind, self.kernel.process_stats(info.pid)) {
            (Kind::Stat, Ok(stats)) => Ok(info.stat_with_usage(&stats)),
            (Kind::Status, Ok(stats)) => Ok(info.status_with_usage(&stats)),
            (Kind::Stat, Err(Errno::ENOSYS)) => Ok(info.stat_text()),
            (Kind::Status, Err(Errno::ENOSYS)) => Ok(info.status_text()),
            (_, Err(Errno::ESRCH)) => Err(Errno::ENOENT),
            (_, Err(error)) => Err(error),
            (Kind::Io, Ok(_)) => unreachable!(),
        }
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
