// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mqueue.h` policy: POSIX message-queue names, attributes and argument limits.
//!
//! The queue object is the file-backed `/tmp` facility in
//! `raven-libc/src/compat/mq_state.rs`; this crate owns the parts that do not need a
//! filesystem or a syscall: the name rules, the FreeBSD `O_CREAT` attribute bounds and the
//! send/receive argument checks. The C-ABI shell turns the typed error into `-1` with `errno`
//! set.
//!
//! Donor: FreeBSD `sys/kern/uipc_mqueue.c` (`kern_kmq_open`, `mqueue_send`,
//! `mqueue_receive`) and `sys/sys/mqueue.h`, BSD-2-Clause. Raven's kernel has no mqueue
//! primitive, so the object itself is a Raven file and record-lock composition; the checks
//! below keep the donor's order and values.

use raven_libc_abi::errno::Errno;
use raven_libc_abi::signal::{SIGEV_NONE, SIGEV_SIGNAL};

use crate::consts::{EINVAL, ENAMETOOLONG, NAME_MAX};

/// `O_NONBLOCK` from `<bits/fcntl.h>` (the FreeBSD-profile value).
pub const O_NONBLOCK: i64 = raven_libc_abi::fcntl::O_NONBLOCK as i64;

/// The highest accepted message priority (`MQ_PRIO_MAX`).
pub const MQ_PRIO_MAX: u32 = 32;

/// The largest accepted `mq_maxmsg` (FreeBSD `maxmsg`).
pub const MQ_MAXMSG: i64 = 100;

/// The largest accepted `mq_msgsize` (FreeBSD `maxmsgsize`).
pub const MQ_MSGSIZE: i64 = 16384;

/// The `mq_maxmsg` used when `O_CREAT` has no `struct mq_attr` (FreeBSD `default_maxmsg`).
pub const DEFAULT_MAXMSG: i64 = 10;

/// The `mq_msgsize` used when `O_CREAT` has no `struct mq_attr` (FreeBSD `default_msgsize`).
pub const DEFAULT_MSGSIZE: i64 = 1024;

/// A message larger than the queue's `mq_msgsize`, or an undersized receive buffer.
pub const EMSGSIZE: Errno = Errno(raven_libc_abi::errno::EMSGSIZE as u16);

/// Validate a POSIX message-queue name (without its terminating NUL).
///
/// The name must begin with `/`, contain no other `/`, and carry `1..=NAME_MAX` characters
/// after the leading slash. `.` and `..` are rejected as the donor's magic directories.
///
/// # Errors
/// `EINVAL` for a malformed name, `ENAMETOOLONG` when the name part exceeds [`NAME_MAX`].
pub fn validate_name(name: &[u8]) -> Result<(), Errno> {
    let Some((first, rest)) = name.split_first() else {
        return Err(EINVAL);
    };
    if *first != b'/' {
        return Err(EINVAL);
    }
    if rest.is_empty() || rest == b"." || rest == b".." {
        return Err(EINVAL);
    }
    if rest.len() > NAME_MAX {
        return Err(ENAMETOOLONG);
    }
    if rest.contains(&b'/') {
        return Err(EINVAL);
    }
    Ok(())
}

/// Validate an `mq_attr` flag word: only `O_NONBLOCK` is defined.
///
/// # Errors
/// `EINVAL` when an undefined flag bit is set.
pub const fn validate_flags(flags: i64) -> Result<(), Errno> {
    if flags & !O_NONBLOCK == 0 {
        Ok(())
    } else {
        Err(EINVAL)
    }
}

/// Validate the `sigev_notify`/`sigev_signo` of an `mq_notify` registration.
///
/// FreeBSD `sys/kern/uipc_mqueue.c::kern_kmq_notify` accepts `SIGEV_SIGNAL`,
/// `SIGEV_THREAD_ID` and `SIGEV_NONE`. Raven's procd path delivers a process-directed signal
/// with the registration's value, so `SIGEV_THREAD_ID` would silently target the process
/// instead of the requested thread: it is refused explicitly rather than misdelivered.
///
/// # Errors
/// `EINVAL` for an undefined notify mode or an invalid signal number.
pub const fn validate_notify(notify: i32, signo: i32) -> Result<(), Errno> {
    match notify {
        SIGEV_NONE => Ok(()),
        SIGEV_SIGNAL => {
            if signo >= 1 && signo <= 64 && !(signo >= 32 && signo <= 34) {
                Ok(())
            } else {
                Err(EINVAL)
            }
        }
        _ => Err(EINVAL),
    }
}

/// Validate the creation geometry of an `mq_attr`.
///
/// FreeBSD checks these bounds only when `O_CREAT` carries an explicit attribute; a missing
/// attribute uses [`DEFAULT_MAXMSG`] and [`DEFAULT_MSGSIZE`]. `mq_curmsgs` is ignored on input.
///
/// # Errors
/// `EINVAL` for a non-positive or oversized `mq_maxmsg`/`mq_msgsize`.
pub const fn validate_create_attr(maxmsg: i64, msgsize: i64) -> Result<(), Errno> {
    if maxmsg <= 0 || maxmsg > MQ_MAXMSG {
        return Err(EINVAL);
    }
    if msgsize <= 0 || msgsize > MQ_MSGSIZE {
        return Err(EINVAL);
    }
    Ok(())
}

/// Validate a send's priority and message size against the queue geometry.
///
/// The donor checks the priority first and then the size.
///
/// # Errors
/// `EINVAL` when `priority >= MQ_PRIO_MAX`; `EMSGSIZE` when `length` exceeds `msgsize`.
pub const fn validate_send(priority: u32, length: usize, msgsize: i64) -> Result<(), Errno> {
    if priority >= MQ_PRIO_MAX {
        return Err(EINVAL);
    }
    if length > msgsize as usize {
        return Err(EMSGSIZE);
    }
    Ok(())
}

/// Validate a receive buffer against the queue geometry.
///
/// POSIX and the donor require the caller's buffer to hold a full `mq_msgsize` message, not
/// merely the next message's length.
///
/// # Errors
/// `EMSGSIZE` when `length < msgsize`.
pub const fn validate_receive_length(length: usize, msgsize: i64) -> Result<(), Errno> {
    if length < msgsize as usize {
        Err(EMSGSIZE)
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[path = "mqueue_ut.rs"]
mod tests;
