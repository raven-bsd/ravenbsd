// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `aio.h` policy: the control block layout, request validation and the completion vocabulary.
//!
//! The C-ABI shell in `raven-libc/src/compat/aio_*.rs` owns the caller pointers, the worker
//! threads and the `errno` writes. This module owns the parts that are pure: the public
//! `struct aiocb` view (the same 168-byte musl layout as `raven-libc-abi`'s opaque record), the
//! FreeBSD submission validation and the cancellation result mapping.
//!
//! `lio_listio` still has no list engine; its entry points report [`unsupported`].

use core::ffi::{c_int, c_void};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::fcntl::{O_DSYNC, O_SYNC};
use raven_libc_abi::signal::{SIGEV_NONE, SIGEV_SIGNAL};
use raven_libc_abi::structs::{Sigevent, Sigval};

use crate::consts::{EINVAL, ENOSYS};

/// The request completed (or was cancelled) successfully.
pub const AIO_CANCELED: i32 = 0;
/// The request could not be cancelled.
pub const AIO_NOTCANCELED: i32 = 1;
/// Every request had already completed.
pub const AIO_ALLDONE: i32 = 2;

/// `lio_listio` opcode: read.
pub const LIO_READ: i32 = 0;
/// `lio_listio` opcode: write.
pub const LIO_WRITE: i32 = 1;
/// `lio_listio` opcode: no operation.
pub const LIO_NOP: i32 = 2;

/// `lio_listio` mode: wait for completion.
pub const LIO_WAIT: i32 = 0;
/// `lio_listio` mode: return immediately.
pub const LIO_NOWAIT: i32 = 1;

/// The operation is queued and has not completed.
pub const EINPROGRESS: Errno = Errno(raven_libc_abi::errno::EINPROGRESS as u16);
/// The operation was cancelled.
pub const ECANCELED: Errno = Errno(raven_libc_abi::errno::ECANCELED as u16);
/// The operation could not be queued; retry later.
pub const EAGAIN: Errno = Errno(raven_libc_abi::errno::EAGAIN as u16);
/// A wait was interrupted by a signal.
pub const EINTR: Errno = Errno(raven_libc_abi::errno::EINTR as u16);
/// A bounded wait expired.
pub const ETIMEDOUT: Errno = Errno(raven_libc_abi::errno::ETIMEDOUT as u16);
/// The operation failed after it was queued.
pub const EIO: Errno = Errno(raven_libc_abi::errno::EIO as u16);

/// The answer the list engine still gives while it has no queue.
#[must_use]
pub const fn unsupported() -> Errno {
    ENOSYS
}

/// The C `struct aiocb` as `aio.h` lays it out (the musl record, 168 bytes, 8-byte aligned).
///
/// `__td`, `__lock`, `__err`, `__ret`, `__next` and `__prev` are reserved for the implementation;
/// the worker writes `__ret`/`__err` and links pending blocks through `__next`/`__prev`.
#[repr(C)]
pub struct ControlBlock {
    /// `aio_fildes`.
    pub aio_fildes: c_int,
    /// `aio_lio_opcode`.
    pub aio_lio_opcode: c_int,
    /// `aio_reqprio`.
    pub aio_reqprio: c_int,
    _pad0: c_int,
    /// `aio_buf`.
    pub aio_buf: *mut c_void,
    /// `aio_nbytes`.
    pub aio_nbytes: usize,
    /// `aio_sigevent`.
    pub aio_sigevent: Sigevent,
    /// `__td` (implementation-private thread handle).
    pub __td: *mut c_void,
    /// `__lock` (implementation-private state words).
    pub __lock: [c_int; 2],
    /// `__err` (completion error, `EINPROGRESS` while pending).
    pub __err: c_int,
    _pad1: c_int,
    /// `__ret` (completion return value).
    pub __ret: isize,
    /// `aio_offset`.
    pub aio_offset: i64,
    /// `__next` (pending list forward link).
    pub __next: *mut ControlBlock,
    /// `__prev` (pending list back link).
    pub __prev: *mut ControlBlock,
    _dummy4: [u8; 16],
}

const _: () = assert!(core::mem::size_of::<ControlBlock>() == 168);
const _: () = assert!(core::mem::align_of::<ControlBlock>() == 8);
const _: () = assert!(core::mem::offset_of!(ControlBlock, aio_fildes) == 0);
const _: () = assert!(core::mem::offset_of!(ControlBlock, aio_lio_opcode) == 4);
const _: () = assert!(core::mem::offset_of!(ControlBlock, aio_reqprio) == 8);
const _: () = assert!(core::mem::offset_of!(ControlBlock, aio_buf) == 16);
const _: () = assert!(core::mem::offset_of!(ControlBlock, aio_nbytes) == 24);
const _: () = assert!(core::mem::offset_of!(ControlBlock, aio_sigevent) == 32);
const _: () = assert!(core::mem::offset_of!(ControlBlock, __td) == 96);
const _: () = assert!(core::mem::offset_of!(ControlBlock, __lock) == 104);
const _: () = assert!(core::mem::offset_of!(ControlBlock, __err) == 112);
const _: () = assert!(core::mem::offset_of!(ControlBlock, __ret) == 120);
const _: () = assert!(core::mem::offset_of!(ControlBlock, aio_offset) == 128);
const _: () = assert!(core::mem::offset_of!(ControlBlock, __next) == 136);
const _: () = assert!(core::mem::offset_of!(ControlBlock, __prev) == 144);

const _: () = assert!(core::mem::size_of::<Sigevent>() == 64);
const _: () = assert!(core::mem::offset_of!(Sigevent, bytes) == 0);

/// The `sigev_notify` word of a `struct sigevent` (`value`, then `signo`, then `notify`).
#[must_use]
pub const fn event_notify(event: &Sigevent) -> i32 {
    (event.bytes[1] >> 32) as i32
}

/// The `sigev_signo` word of a `struct sigevent`.
#[must_use]
pub const fn event_signo(event: &Sigevent) -> i32 {
    event.bytes[1] as i32
}

/// The `sigev_value` word of a `struct sigevent`.
#[must_use]
pub const fn event_value(event: &Sigevent) -> Sigval {
    Sigval {
        bytes: [event.bytes[0]],
    }
}

/// Validate a `lio_listio` list length.
///
/// # Errors
/// `EINVAL` when `count` is negative.
pub const fn validate_count(count: i32) -> Result<(), Errno> {
    if count < 0 { Err(EINVAL) } else { Ok(()) }
}

/// Validate an `aio_lio_opcode` value.
///
/// # Errors
/// `EINVAL` when `opcode` is not one of `LIO_READ`, `LIO_WRITE` or `LIO_NOP`.
pub const fn validate_opcode(opcode: i32) -> Result<(), Errno> {
    if opcode == LIO_READ || opcode == LIO_WRITE || opcode == LIO_NOP {
        Ok(())
    } else {
        Err(EINVAL)
    }
}

/// Validate a `lio_listio` mode.
///
/// # Errors
/// `EINVAL` when `mode` is not `LIO_WAIT` or `LIO_NOWAIT`.
pub const fn validate_mode(mode: i32) -> Result<(), Errno> {
    if mode == LIO_WAIT || mode == LIO_NOWAIT {
        Ok(())
    } else {
        Err(EINVAL)
    }
}

/// Validate `aio_nbytes` against the `ssize_t` result range.
///
/// # Errors
/// `EINVAL` when the byte count cannot be represented by the `ssize_t` completion value.
pub const fn validate_nbytes(nbytes: usize) -> Result<(), Errno> {
    if nbytes > isize::MAX as usize {
        Err(EINVAL)
    } else {
        Ok(())
    }
}

/// Validate a read/write buffer pointer against its byte count.
///
/// # Errors
/// `EFAULT` when a non-empty transfer names a null buffer.
pub const fn validate_buffer(empty: bool, nbytes: usize) -> Result<(), Errno> {
    if nbytes != 0 && empty {
        Err(crate::consts::EFAULT)
    } else {
        Ok(())
    }
}

/// Validate the positional offset of a read/write request.
///
/// # Errors
/// `EINVAL` for a negative offset, as FreeBSD `aio_aqueue` rejects it for a non-`VCHR` file.
pub const fn validate_offset(op: i32, offset: i64) -> Result<(), Errno> {
    if (op == LIO_READ || op == LIO_WRITE) && offset < 0 {
        Err(EINVAL)
    } else {
        Ok(())
    }
}

/// Validate the `aio_fsync` operation word.
///
/// # Errors
/// `EINVAL` when `op` is neither `O_SYNC` nor `O_DSYNC`.
pub const fn validate_fsync_op(op: i32) -> Result<(), Errno> {
    if op == O_SYNC || op == O_DSYNC {
        Ok(())
    } else {
        Err(EINVAL)
    }
}

/// Validate the completion notification mode a request asks for.
///
/// # Errors
/// `EINVAL` for any mode besides `SIGEV_NONE` and `SIGEV_SIGNAL`; the libc has no kqueue AIO
/// filter and no thread-notification policy for this facility.
pub const fn validate_notify(notify: i32) -> Result<(), Errno> {
    if notify == SIGEV_NONE || notify == SIGEV_SIGNAL {
        Ok(())
    } else {
        Err(EINVAL)
    }
}

/// Validate the `sigev_signo` of a `SIGEV_SIGNAL` request.
///
/// # Errors
/// `EINVAL` when the signal number is outside `1..=SIGRTMAX`.
pub const fn validate_signal(signo: i32) -> Result<(), Errno> {
    if signo >= 1 && signo <= raven_libc_abi::signal::SIGRTMAX {
        Ok(())
    } else {
        Err(EINVAL)
    }
}

/// Map the cancellation scan to the POSIX `aio_cancel` result.
#[must_use]
pub const fn cancel_code(cancelled: bool, not_cancelled: bool) -> i32 {
    if not_cancelled {
        AIO_NOTCANCELED
    } else if cancelled {
        AIO_CANCELED
    } else {
        AIO_ALLDONE
    }
}

#[cfg(test)]
#[path = "aio_ut.rs"]
mod tests;
