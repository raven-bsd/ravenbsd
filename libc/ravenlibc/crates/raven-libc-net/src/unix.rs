// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The `AF_UNIX` seam (PG-43).
//!
//! The kernel supplies a duplex endpoint pair (K208); this seam owns the libc-side policy:
//! socket-type flags at pair time, the shutdown selector, and the data/readiness operations that
//! are selected only for `AF_UNIX` records.
use alloc::vec::Vec;

use crate::ErrnoExt;

use raven_libc_abi::errno::Errno;
use raven_libc_abi::socket::{SCM_RIGHTS, SOL_SOCKET};

use crate::{NetBackend, ReadDone, Sock, WaitItem};

/// The kernel-stamped creator credentials of one duplex endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnixCred {
    /// Creator pid.
    pub pid: u64,
    /// Creator real uid.
    pub uid: u32,
    /// Creator real gid.
    pub gid: u32,
}

/// One received AF_UNIX message with its already-marshalled C control buffer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnixRecv {
    /// Data bytes copied into the caller's iovecs.
    pub len: usize,
    /// C `cmsghdr` records (already installed fds in `SCM_RIGHTS` payloads).
    pub control: Vec<u8>,
    /// Output `MSG_*` flags in the public ABI domain.
    pub flags: i32,
}

/// Raw K210 `MSG_CTRUNC` (`0x20`, the FreeBSD/NetBSD bit; not the public ABI bit).
pub const RAW_MSG_CTRUNC: u32 = 0x20;

/// Translate a raw K210 receive flag word to the public ABI `MSG_*` domain.
///
/// K210 returns the FreeBSD/NetBSD `MSG_CTRUNC` bit (`0x20`); the public ABI uses the Linux
/// numbering, where `MSG_TRUNC` is `0x20` and `MSG_CTRUNC` is `0x08`. Passing the raw bit through
/// would report lost control data as data truncation.
#[must_use]
pub fn public_recv_flags(raw: u32) -> i32 {
    let mut flags = 0;
    if raw & RAW_MSG_CTRUNC != 0 {
        flags |= raven_libc_abi::socket::MSG_CTRUNC;
    }
    flags
}

/// Validate the raw control records and return each record's handle ids.
///
/// K210 writes whole records only and preserves the sender's cmsg boundaries (K521). A partial
/// record, a boundary overflow or a total that disagrees with `handle_count` is a protocol error.
pub fn parse_raw_records(
    control: &[u8],
    used: usize,
    count: usize,
) -> Result<Vec<Vec<u32>>, Errno> {
    if used == 0 || used > control.len() {
        return Err(Errno::EPROTO);
    }
    let mut records = Vec::new();
    let mut total = 0usize;
    let mut offset = 0usize;
    while offset < used {
        let remaining = used.saturating_sub(offset);
        if remaining < crate::cmsg::HEADER_LEN {
            return Err(Errno::EPROTO);
        }
        let record = usize::try_from(u32_at(control, offset)?).unwrap_or(usize::MAX);
        let level = u32_at(control, offset.saturating_add(4))?;
        let kind = u32_at(control, offset.saturating_add(8))?;
        let stated =
            usize::try_from(u32_at(control, offset.saturating_add(12))?).unwrap_or(usize::MAX);
        if record < crate::cmsg::HEADER_LEN
            || !record.is_multiple_of(4)
            || record > remaining
            || record != crate::cmsg::HEADER_LEN.saturating_add(stated.saturating_mul(4))
            || level != SOL_SOCKET as u32
            || kind != SCM_RIGHTS as u32
        {
            return Err(Errno::EPROTO);
        }
        let mut handles = Vec::with_capacity(stated);
        for index in 0..stated {
            handles.push(u32_at(
                control,
                offset
                    .saturating_add(crate::cmsg::HEADER_LEN)
                    .saturating_add(index.saturating_mul(4)),
            )?);
        }
        total = total.saturating_add(stated);
        if total > count {
            return Err(Errno::EPROTO);
        }
        records.push(handles);
        offset = offset.saturating_add(record);
    }
    if offset != used || total != count {
        return Err(Errno::EPROTO);
    }
    Ok(records)
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, Errno> {
    let slice = bytes
        .get(offset..offset.saturating_add(4))
        .ok_or(Errno::EPROTO)?;
    let array: [u8; 4] = slice.try_into().map_err(|_| Errno::EPROTO)?;
    Ok(u32::from_le_bytes(array))
}

/// The POSIX `shutdown(2)` selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnixShutdown {
    /// `SHUT_RD`.
    Read,
    /// `SHUT_WR`.
    Write,
    /// `SHUT_RDWR`.
    Both,
}

impl UnixShutdown {
    /// Decode a POSIX selector; an unknown value is `None` (`EINVAL` at the caller).
    #[must_use]
    pub const fn from_posix(how: i32) -> Option<Self> {
        match how {
            0 => Some(Self::Read),
            1 => Some(Self::Write),
            2 => Some(Self::Both),
            _ => None,
        }
    }

    /// The POSIX selector value.
    #[must_use]
    pub const fn as_posix(self) -> u8 {
        match self {
            Self::Read => 0,
            Self::Write => 1,
            Self::Both => 2,
        }
    }
}

/// Kernel channel and VFS operations for Unix-domain sockets.
pub trait UnixBackend {
    /// Create an unnamed stream or datagram pair.
    fn pair(&self, ty: i32) -> Result<(Sock, Sock), Errno>;

    /// Create an unnamed pair for the socket type and requested descriptor flags.
    ///
    /// Backends whose pair primitive has no flag word (the fake and `NoUnix`) inherit this
    /// default. The target backend adds the `SOCK_DGRAM` message-mode bit and always creates
    /// kernel endpoints non-blocking because the endpoint has no runtime flag setter; the libc
    /// OFD status owns `O_NONBLOCK` and `O_CLOEXEC`.
    fn pair_flags(&self, ty: i32, _nonblock: bool, _cloexec: bool) -> Result<(Sock, Sock), Errno> {
        self.pair(ty)
    }

    /// Bind a path.
    fn bind(&self, path: &[u8]) -> Result<Sock, Errno>;

    /// Connect to a bound path.
    fn connect(&self, path: &[u8]) -> Result<Sock, Errno>;

    /// Read one endpoint.
    ///
    /// The default uses the backend's raw `READ`; a target backend overrides this only if it has
    /// a different data path. The fake keeps the same default so the host tests exercise the
    /// routing without a kernel.
    fn unix_read(
        &self,
        backend: &dyn NetBackend,
        sock: Sock,
        buf: &mut [u8],
    ) -> Result<ReadDone, Errno> {
        backend.read(sock, buf)
    }

    /// Peek one endpoint without consuming it.
    fn unix_peek(
        &self,
        backend: &dyn NetBackend,
        sock: Sock,
        buf: &mut [u8],
    ) -> Result<ReadDone, Errno> {
        backend.peek(sock, buf)
    }

    /// Write one endpoint.
    fn unix_write(
        &self,
        backend: &dyn NetBackend,
        sock: Sock,
        data: &[u8],
    ) -> Result<usize, Errno> {
        backend.write(sock, data, None)
    }

    /// Shut down the read, write or both directions.
    fn shutdown(&self, _sock: Sock, _how: UnixShutdown) -> Result<(), Errno> {
        Err(Errno::EAFNOSUPPORT)
    }

    /// Wait for readability or writability.
    fn unix_wait(
        &self,
        backend: &dyn NetBackend,
        items: &mut [WaitItem],
        timeout_ms: Option<u64>,
    ) -> Result<usize, Errno> {
        backend.wait(items, timeout_ms)
    }

    /// Send data plus a C `msghdr` control buffer.
    ///
    /// The target backend parses the C `SCM_RIGHTS` records, resolves each descriptor to a kernel
    /// handle and calls the K210 control send. The fake has no hardware path and rejects control.
    fn unix_sendmsg<B: NetBackend + ?Sized>(
        &self,
        _backend: &B,
        _sock: Sock,
        _data: &[u8],
        _control: &[u8],
        _flags: i32,
    ) -> Result<usize, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    /// Receive one message plus its C control records.
    ///
    /// The target backend installs the kernel-returned handles as descriptors with `adopt`, then
    /// returns a ready-to-copy C `cmsghdr` buffer. `control_capacity` is the caller's
    /// `msg_controllen`.
    fn unix_recvmsg<B: NetBackend + ?Sized>(
        &self,
        _backend: &B,
        _sock: Sock,
        _data: &mut [u8],
        _control_capacity: usize,
        _flags: i32,
    ) -> Result<UnixRecv, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    /// The kernel-stamped credentials of the connected endpoint.
    fn peercred(&self, _sock: Sock) -> Result<UnixCred, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

/// The default: PG-43 is absent, so every method returns `EAFNOSUPPORT`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoUnix;

impl UnixBackend for NoUnix {
    fn pair(&self, _ty: i32) -> Result<(Sock, Sock), Errno> {
        Err(Errno::EAFNOSUPPORT)
    }

    fn bind(&self, _path: &[u8]) -> Result<Sock, Errno> {
        Err(Errno::EAFNOSUPPORT)
    }

    fn connect(&self, _path: &[u8]) -> Result<Sock, Errno> {
        Err(Errno::EAFNOSUPPORT)
    }
}

#[cfg(test)]
#[path = "unix_ut.rs"]
mod tests;
