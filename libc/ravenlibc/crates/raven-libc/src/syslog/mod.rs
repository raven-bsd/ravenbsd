// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `<syslog.h>` state and shared formatting.
//!
//! The base has no `/dev/log` daemon, so `vsyslog` formats the message with the shared
//! `vsnprintf` engine and writes it to standard error. That is honest local logging, not a
//! fabricated remote or daemon answer. The ident, facility and mask are process state.
//!
//! The reentrant `vsyslog_r` reads the same ident/facility/mask fields from the caller's
//! `struct syslog_data` and keeps the same local stderr sink; it never writes the process
//! globals. The pure rendering and mask rules are host-tested in `vsyslog_ut.rs`.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int};
use core::sync::atomic::{AtomicI32, Ordering};

#[cfg(target_os = "none")]
use raven_libc_abi::errno::Errno;

#[cfg(target_os = "none")]
use crate::stdio::va::List;

#[cfg(target_os = "none")]
mod closelog;
#[cfg(target_os = "none")]
mod openlog;
#[cfg(target_os = "none")]
mod setlogmask;
#[cfg(target_os = "none")]
mod trampolines;
#[cfg(target_os = "none")]
pub(crate) mod vsyslog;

/// `LOG_PRIMASK`: the severity bits of a priority value.
const LOG_PRIMASK: c_int = 7;
/// `LOG_FACMASK`: the facility bits of a priority value.
pub(crate) const LOG_FACMASK: c_int = 0x3f8;

/// The reentrant `struct syslog_data` of `<syslog.h>` (the BSD/K605 layout).
///
/// The field order, offsets and the 256-byte hostname are the ones the public
/// header declares (NetBSD `sys/sys/syslog.h`), so a C caller's
/// `SYSLOG_DATA_INIT` object and this Rust view are the same memory.
#[repr(C)]
pub struct SyslogData {
    /// The structure version; `SYSLOG_DATA_INIT` sets 1.
    pub log_version: c_int,
    /// The socket descriptor, or -1.
    pub log_file: c_int,
    /// Whether the socket is connected.
    pub log_connected: c_int,
    /// Whether the structure was opened.
    pub log_opened: c_int,
    /// `LOG_PERROR`/`LOG_PID` option bits.
    pub log_stat: c_int,
    /// The ident tag, or NULL for none.
    pub log_tag: *const c_char,
    /// The cached host name.
    pub log_hostname: [c_char; 256],
    /// The default facility when the priority carries none.
    pub log_fac: c_int,
    /// The severity mask tested before the sink write.
    pub log_mask: c_int,
}

struct IdentCell(UnsafeCell<alloc::vec::Vec<u8>>);

// SAFETY: the shell is single-threaded until C57; `openlog`/`vsyslog` are one call at a time.
unsafe impl Sync for IdentCell {}

static IDENT: IdentCell = IdentCell(UnsafeCell::new(alloc::vec::Vec::new()));
static OPTION: AtomicI32 = AtomicI32::new(0);
static FACILITY: AtomicI32 = AtomicI32::new(1 << 3);
static MASK: AtomicI32 = AtomicI32::new(0xff);

/// The current ident bytes.
pub(crate) fn ident() -> &'static [u8] {
    // SAFETY: single-threaded access; the cell outlives the borrow.
    unsafe { &*IDENT.0.get() }
}

/// The current facility.
pub(crate) fn facility() -> c_int {
    FACILITY.load(Ordering::Relaxed)
}

/// Whether a priority is enabled by the current mask.
pub(crate) fn enabled(priority: c_int) -> bool {
    enabled_in(MASK.load(Ordering::Relaxed), priority)
}

/// Whether a priority is enabled by an explicit mask.
pub(crate) fn enabled_in(mask: c_int, priority: c_int) -> bool {
    mask & (1 << (priority & LOG_PRIMASK)) != 0
}

fn push(out: &mut [u8], position: &mut usize, bytes: &[u8]) -> bool {
    let Some(end) = position.checked_add(bytes.len()) else {
        return false;
    };
    let Some(slot) = out.get_mut(*position..end) else {
        return false;
    };
    slot.copy_from_slice(bytes);
    *position = end;
    true
}

/// Render `<priority>tag: message\n` into `out`, returning the written length.
///
/// A priority with no facility bits takes `facility`, as the BSD donor does.
pub(crate) fn format_line(
    tag: &[u8],
    facility: c_int,
    priority: c_int,
    message: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let value = if priority & LOG_FACMASK == 0 {
        priority | facility
    } else {
        priority
    };
    let mut position = 0usize;
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    let mut number = value;
    loop {
        let slot = digits.get_mut(count)?;
        *slot = b'0'.wrapping_add((number % 10) as u8);
        count = count.saturating_add(1);
        number /= 10;
        if number == 0 {
            break;
        }
    }
    let mut ok = push(out, &mut position, b"<");
    for index in (0..count).rev() {
        let digit = digits.get(index).copied()?;
        ok = ok && push(out, &mut position, &[digit]);
    }
    ok = ok && push(out, &mut position, b">");
    if !tag.is_empty() {
        ok = ok && push(out, &mut position, tag) && push(out, &mut position, b": ");
    }
    ok = ok && push(out, &mut position, message) && push(out, &mut position, b"\n");
    if ok { Some(position) } else { None }
}

/// Deliver a record through native logging; stderr is opt-in (`LOG_PERROR`).
pub(crate) fn deliver(
    options: c_int,
    bytes: &[u8],
    mut native: impl FnMut(&[u8]),
    mut stderr: impl FnMut(&[u8]),
) {
    native(bytes);
    if options & 0x20 != 0 {
        stderr(bytes);
    }
}

#[cfg(target_os = "none")]
fn send(options: c_int, bytes: &[u8]) {
    deliver(
        options,
        bytes,
        |record| {
            let _ = raven_libc_sys::sys::log_write(record);
        },
        |record| {
            let _ = crate::ffi::platform::global().write(2, record);
        },
    );
}

/// Format one message and write it to system logging.
///
/// # Safety
/// `format` is NUL terminated; `list` is the trampoline's `va_list`.
#[cfg(target_os = "none")]
pub(crate) unsafe fn emit(priority: c_int, format: *const c_char, list: *mut List) {
    if format.is_null() {
        crate::ffi::errno::set(Errno(22));
        return;
    }
    let mut line = [0u8; 512];
    // SAFETY: the caller's format contract and trap.
    let written = unsafe {
        crate::stdio::vsnprintf::vsnprintf(
            line.as_mut_ptr().cast::<c_char>(),
            line.len(),
            format,
            list,
        )
    };
    if written < 0 {
        return;
    }
    let length = usize::try_from(written)
        .unwrap_or(0)
        .min(line.len().saturating_sub(1));
    let message = line.get(..length).unwrap_or(&[]);

    let mut out = [0u8; 768];
    let Some(position) = format_line(ident(), facility(), priority, message, &mut out) else {
        crate::ffi::errno::set(Errno(7));
        return;
    };
    if enabled(priority) {
        send(
            OPTION.load(Ordering::Relaxed),
            out.get(..position).unwrap_or(&[]),
        );
    }
}

/// `closelog_r`: reset the caller's reentrant state.
///
/// NetBSD `lib/libc/gen/xsyslog.c` closes the socket, clears the connection
/// flags and drops the tag. The base has no socket, so the reset is the
/// equivalent state change.
pub(crate) fn close_r(data: &mut SyslogData) {
    data.log_file = -1;
    data.log_connected = 0;
    data.log_opened = 0;
    data.log_tag = core::ptr::null();
}

/// Format one reentrant message from `data` and write it to native logging.
///
/// # Safety
/// `data` is NULL or points to a readable `struct syslog_data`; `format` is NUL terminated;
/// `list` is the trampoline's `va_list`.
#[cfg(target_os = "none")]
pub(crate) unsafe fn emit_r(
    priority: c_int,
    data: *mut SyslogData,
    format: *const c_char,
    list: *mut List,
) {
    if data.is_null() || format.is_null() {
        crate::ffi::errno::set(Errno(22));
        return;
    }
    // SAFETY: the caller's readable syslog_data contract.
    let data = unsafe { &*data };
    let mut line = [0u8; 512];
    // SAFETY: the caller's format contract and trap.
    let written = unsafe {
        crate::stdio::vsnprintf::vsnprintf(
            line.as_mut_ptr().cast::<c_char>(),
            line.len(),
            format,
            list,
        )
    };
    if written < 0 {
        return;
    }
    let length = usize::try_from(written)
        .unwrap_or(0)
        .min(line.len().saturating_sub(1));
    let message = line.get(..length).unwrap_or(&[]);
    let tag = if data.log_tag.is_null() {
        &[][..]
    } else {
        // SAFETY: the caller's NULL-terminated tag contract.
        unsafe { crate::ffi::cstr::slice(data.log_tag) }
    };

    let mut out = [0u8; 768];
    let Some(position) = format_line(tag, data.log_fac, priority, message, &mut out) else {
        crate::ffi::errno::set(Errno(7));
        return;
    };
    if enabled_in(data.log_mask, priority) {
        send(data.log_stat, out.get(..position).unwrap_or(&[]));
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "vsyslog_ut.rs"]
mod tests;
