// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! FreeBSD `sendfile(2)`: the file-to-socket ABI.
//!
//! Ports the observable contract of FreeBSD `sys/kern/kern_sendfile.c`
//! (`kern_sendfile`, `sys_sendfile`) at revision
//! `133344405f532bd54ff3629a77d4c4e062f01fdb`: a by-value offset, `nbytes == 0`
//! meaning "to EOF", optional header/trailer iovecs, the total socket bytes in
//! `*sbytes`, and the partial-send `EAGAIN` of a non-blocking socket. Raven has no
//! zero-copy file-to-socket primitive, so the data path is the same 64 KiB bounce
//! loop the Linux personality uses; the FreeBSD call shape and the socket byte
//! stream are the contract.

use core::ffi::c_int;

use alloc::vec::Vec;

use raven_libc_abi::errno::{EINVAL, EIO, ENOMEM, EOVERFLOW, Errno};
#[cfg(target_os = "none")]
use raven_libc_abi::limits::IOV_MAX;
use raven_libc_abi::structs::Iovec;

/// The bounce-buffer size.
pub(crate) const BOUNCE: usize = 65536;

fn error(number: i32) -> Errno {
    Errno::from_generated(number)
}

fn invalid() -> Errno {
    error(EINVAL)
}

fn overflow() -> Errno {
    error(EOVERFLOW)
}

fn io_error() -> Errno {
    error(EIO)
}

/// The file and socket operations the transfer needs.
pub(crate) trait SendFileIo {
    /// Read from `fd` at `offset` without moving the descriptor position.
    fn pread(&mut self, fd: c_int, buffer: &mut [u8], offset: i64) -> Result<usize, Errno>;
    /// Write to the socket.
    fn write(&mut self, fd: c_int, buffer: &[u8]) -> Result<usize, Errno>;
}

/// The FreeBSD `struct sf_hdtr` record.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct SfHdtr {
    /// The header iovec array.
    pub headers: *const Iovec,
    /// The number of header iovecs.
    pub hdr_cnt: c_int,
    /// The trailer iovec array.
    pub trailers: *const Iovec,
    /// The number of trailer iovecs.
    pub trl_cnt: c_int,
}

/// The validated header/trailer byte views.
pub(crate) struct SendFileVecs<'a> {
    /// Header bytes, emitted before the file data.
    pub headers: &'a [&'a [u8]],
    /// Trailer bytes, emitted after the file data.
    pub trailers: &'a [&'a [u8]],
}

fn bounce() -> Result<Vec<u8>, Errno> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(BOUNCE)
        .map_err(|_| error(ENOMEM))?;
    buffer.resize(BOUNCE, 0);
    Ok(buffer)
}

/// `Ok(bytes written)` or the socket error; `sbytes` keeps the running total.
fn write_all<F: SendFileIo>(
    io: &mut F,
    fd: c_int,
    bytes: &[u8],
    sbytes: &mut i64,
) -> Result<usize, Errno> {
    let mut written = 0usize;
    while written < bytes.len() {
        let Some(piece) = bytes.get(written..) else {
            return Err(overflow());
        };
        let step = io.write(fd, piece)?;
        if step == 0 || step > piece.len() {
            return Err(io_error());
        }
        written = written.checked_add(step).ok_or_else(overflow)?;
        let count = i64::try_from(step).map_err(|_| overflow())?;
        *sbytes = (*sbytes).checked_add(count).ok_or_else(overflow)?;
    }
    Ok(written)
}

/// `sendfile(fd, s, offset, nbytes, hdtr, sbytes, flags)`.
///
/// `sbytes` receives the total number of bytes written to the socket, including
/// headers and trailers, also when the call fails after a partial send.
// The seam adds one argument to the seven-argument FreeBSD ABI; grouping it would hide the
// donor call shape the ABI row pins.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sendfile_impl<F: SendFileIo>(
    io: &mut F,
    fd: c_int,
    sock: c_int,
    offset: i64,
    nbytes: usize,
    hdtr: Option<&SendFileVecs<'_>>,
    sbytes: &mut i64,
    _flags: c_int,
) -> Result<(), Errno> {
    *sbytes = 0;
    if offset < 0 {
        return Err(invalid());
    }
    let mut buffer = bounce()?;
    if let Some(hdtr) = hdtr {
        for header in hdtr.headers {
            write_all(io, sock, header, sbytes)?;
        }
    }
    let limit = if nbytes == 0 { None } else { Some(nbytes) };
    let mut file_sent = 0usize;
    loop {
        let remaining = match limit {
            Some(limit) => limit.checked_sub(file_sent).ok_or_else(overflow)?,
            None => BOUNCE,
        };
        if remaining == 0 {
            break;
        }
        let chunk = remaining.min(BOUNCE);
        let Some(window) = buffer.get_mut(..chunk) else {
            return Err(overflow());
        };
        let advanced = i64::try_from(file_sent).map_err(|_| overflow())?;
        let position = offset.checked_add(advanced).ok_or_else(overflow)?;
        let read = io.pread(fd, window, position)?;
        if read == 0 {
            break;
        }
        let Some(source) = buffer.get(..read) else {
            return Err(overflow());
        };
        let written = write_all(io, sock, source, sbytes)?;
        file_sent = file_sent.checked_add(written).ok_or_else(overflow)?;
        if read < chunk {
            break;
        }
    }
    if let Some(hdtr) = hdtr {
        for trailer in hdtr.trailers {
            write_all(io, sock, trailer, sbytes)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "none")]
fn platform_error(value: raven_libc_platform::Errno) -> Errno {
    Errno(value.0)
}

/// The real file/socket seam.
#[cfg(target_os = "none")]
struct RealSendFile;

#[cfg(target_os = "none")]
impl SendFileIo for RealSendFile {
    fn pread(&mut self, fd: c_int, buffer: &mut [u8], offset: i64) -> Result<usize, Errno> {
        crate::ffi::platform::global()
            .pread(fd, buffer, offset)
            .map_err(platform_error)
    }

    fn write(&mut self, fd: c_int, buffer: &[u8]) -> Result<usize, Errno> {
        crate::ffi::platform::global()
            .write(fd, buffer)
            .map_err(platform_error)
    }
}

/// Read the caller's iovec array, rejecting a negative or oversized count.
///
/// # Safety
/// `pointer` is NULL with a zero `count`, or points to `count` initialised entries
/// whose bases are readable for their lengths.
#[cfg(target_os = "none")]
unsafe fn collect<'a>(pointer: *const Iovec, count: c_int) -> Result<Vec<&'a [u8]>, Errno> {
    if !(0..=IOV_MAX).contains(&count) {
        return Err(invalid());
    }
    // SAFETY: the caller's `struct sf_hdtr` iovec contract.
    unsafe { crate::ffi::iov::slices(pointer, count) }
}

/// Validate `hdtr` and run the transfer.
///
/// # Safety
/// `hdtr` is NULL or points to a readable `struct sf_hdtr` whose iovec arrays are
/// readable for their counts.
#[cfg(target_os = "none")]
#[expect(
    clippy::too_many_arguments,
    reason = "The exported sendfile call forwards its ABI arguments together"
)]
unsafe fn call<F: SendFileIo>(
    io: &mut F,
    fd: c_int,
    sock: c_int,
    offset: i64,
    nbytes: usize,
    hdtr: *const SfHdtr,
    sbytes: &mut i64,
    flags: c_int,
) -> Result<(), Errno> {
    let record = if hdtr.is_null() {
        None
    } else {
        // SAFETY: the caller grants a readable struct sf_hdtr.
        Some(unsafe { core::ptr::read_unaligned(hdtr) })
    };
    let headers = match record {
        // SAFETY: forwarded from this function's contract.
        Some(record) => unsafe { collect(record.headers, record.hdr_cnt)? },
        None => Vec::new(),
    };
    let trailers = match record {
        // SAFETY: forwarded from this function's contract.
        Some(record) => unsafe { collect(record.trailers, record.trl_cnt)? },
        None => Vec::new(),
    };
    let vecs = SendFileVecs {
        headers: &headers,
        trailers: &trailers,
    };
    sendfile_impl(
        io,
        fd,
        sock,
        offset,
        nbytes,
        record.as_ref().map(|_| &vecs),
        sbytes,
        flags,
    )
}

/// Send a file to a socket with the FreeBSD seven-argument ABI.
///
/// # Safety
/// `hdtr` is NULL or points to a readable `struct sf_hdtr` whose iovec arrays are
/// readable for their counts; `sbytes` is NULL or points to a writable `off_t`.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sendfile(
    fd: c_int,
    sock: c_int,
    offset: i64,
    nbytes: usize,
    hdtr: *const SfHdtr,
    sbytes: *mut i64,
    flags: c_int,
) -> c_int {
    let mut sent = 0i64;
    // SAFETY: the caller's `sendfile` pointer contract.
    let result = unsafe {
        call(
            &mut RealSendFile,
            fd,
            sock,
            offset,
            nbytes,
            hdtr,
            &mut sent,
            flags,
        )
    };
    if !sbytes.is_null() {
        // SAFETY: the caller granted one writable off_t.
        unsafe { core::ptr::write_unaligned(sbytes, sent) };
    }
    crate::ffi::ret::int(result.map(|()| 0))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "sendfile_ut.rs"]
mod tests;
