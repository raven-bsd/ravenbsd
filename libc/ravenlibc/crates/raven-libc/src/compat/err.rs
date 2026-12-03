// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `err(3)`/`warn(3)`: the FreeBSD `lib/libc/gen/err.c` family over C59's variadic
//! trampolines.
//!
//! The variadic names (`err`, `errx`, `warn`, `warnx`, `errc`, `warnc`) are the trampolines of
//! `crate::va::table`; this module owns their `v*` targets. The line is the donor shape
//! `progname: [format: ]strerror(code)\n`; `err*` exits with the caller's status, `warn*` keeps
//! the caller's `errno`. Each export has its own submodule so the archive's one-member text
//! budget (A3) stays small.

use core::ffi::c_char;
#[cfg(target_os = "none")]
use core::ffi::c_int;

const MAX_MESSAGE: usize = 512;
const MAX_LINE: usize = 768;

/// Append `bytes` to the line and advance `position`.
fn push(out: &mut [u8], position: &mut usize, bytes: &[u8]) -> Option<()> {
    let end = position.checked_add(bytes.len())?;
    out.get_mut(*position..end)?.copy_from_slice(bytes);
    *position = end;
    Some(())
}

/// The `strerror` text of `code`.
fn error_text(code: i32) -> &'static [u8] {
    raven_libc_str::errmsg::strerror::message(code).unwrap_or(b"Unknown error")
}

/// Build the FreeBSD `err.c` line: `progname: [message: ]error\n`.
///
/// `message` is the already-formatted `fmt`; `error` is the `errno` text to append.
fn build_line(
    progname: &[u8],
    message: Option<&[u8]>,
    error: Option<i32>,
    out: &mut [u8],
) -> Option<usize> {
    let mut position = 0usize;
    push(out, &mut position, progname)?;
    push(out, &mut position, b": ")?;
    if let Some(message) = message {
        push(out, &mut position, message)?;
        if error.is_some() {
            push(out, &mut position, b": ")?;
        }
    }
    if let Some(code) = error {
        push(out, &mut position, error_text(code))?;
    }
    push(out, &mut position, b"\n")?;
    Some(position)
}

#[cfg(target_os = "none")]
use crate::stdio::va::List;

/// Format `format`/`list` into `message`; `None` when `format` is NULL.
///
/// # Safety
/// `format` is NULL or NUL terminated; `list` was built by the matching trampoline.
#[cfg(target_os = "none")]
unsafe fn format_message(
    format: *const c_char,
    list: *mut List,
    message: &mut [u8; MAX_MESSAGE],
) -> Option<usize> {
    if format.is_null() {
        return None;
    }
    // SAFETY: the caller's format and trampoline contracts.
    let written = unsafe {
        crate::stdio::vsnprintf::vsnprintf(
            message.as_mut_ptr().cast::<c_char>(),
            message.len(),
            format,
            list,
        )
    };
    if written < 0 {
        return Some(0);
    }
    let length = usize::try_from(written)
        .unwrap_or(0)
        .min(message.len().saturating_sub(1));
    Some(length)
}

/// Emit one line and optionally exit.
///
/// # Safety
/// `format` is NULL or NUL terminated; `list` was built by the matching trampoline.
#[cfg(target_os = "none")]
unsafe fn emit(
    format: *const c_char,
    list: *mut List,
    error: Option<i32>,
    exit_status: Option<c_int>,
) {
    let mut message = [0u8; MAX_MESSAGE];
    // SAFETY: the caller's format and trampoline contracts.
    let length = unsafe { format_message(format, list, &mut message) };
    let message = length.map(|length| message.get(..length).unwrap_or(&[]));
    // SAFETY: `getprogname` returns the process's NUL-terminated name.
    let progname = unsafe { crate::ffi::cstr::slice(crate::process::getprogname::getprogname()) };
    let mut line = [0u8; MAX_LINE];
    if let Some(length) = build_line(progname, message, error, &mut line) {
        let _ = crate::netdb::write::write_all(2, line.get(..length).unwrap_or(&[]));
    }
    if let Some(status) = exit_status {
        crate::stdlib::exit::exit(status);
    }
}

/// `verr`: print `progname: format: strerror(errno)` and exit.
#[cfg(target_os = "none")]
mod verr {
    use super::{List, emit};
    use core::ffi::{c_char, c_int};

    crate::raven_variadic!(prefix: "", export: "err", target: verr, named: 2);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `err` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn verr(eval: c_int, format: *const c_char, list: *mut List) {
        let code = crate::ffi::errno::get();
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, Some(code), Some(eval)) };
    }
}

/// `verrx`: print `progname: format` and exit.
#[cfg(target_os = "none")]
mod verrx {
    use super::{List, emit};
    use core::ffi::{c_char, c_int};

    crate::raven_variadic!(prefix: "", export: "errx", target: verrx, named: 2);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `errx` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn verrx(eval: c_int, format: *const c_char, list: *mut List) {
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, None, Some(eval)) };
    }
}

/// `verrc`: print `progname: format: strerror(code)` and exit.
#[cfg(target_os = "none")]
mod verrc {
    use super::{List, emit};
    use core::ffi::{c_char, c_int};

    crate::raven_variadic!(prefix: "", export: "errc", target: verrc, named: 3);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `errc` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn verrc(
        eval: c_int,
        code: c_int,
        format: *const c_char,
        list: *mut List,
    ) {
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, Some(code), Some(eval)) };
    }
}

/// `vwarn`: print `progname: format: strerror(errno)` and keep `errno`.
#[cfg(target_os = "none")]
mod vwarn {
    use super::{List, emit};
    use core::ffi::c_char;

    crate::raven_variadic!(prefix: "", export: "warn", target: vwarn, named: 1);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `warn` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vwarn(format: *const c_char, list: *mut List) {
        let saved = crate::ffi::errno::get();
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, Some(saved), None) };
        crate::ffi::errno::set_raw(saved);
    }
}

/// `vwarnx`: print `progname: format` and keep `errno`.
#[cfg(target_os = "none")]
mod vwarnx {
    use super::{List, emit};
    use core::ffi::c_char;

    crate::raven_variadic!(prefix: "", export: "warnx", target: vwarnx, named: 1);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `warnx` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vwarnx(format: *const c_char, list: *mut List) {
        let saved = crate::ffi::errno::get();
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, None, None) };
        crate::ffi::errno::set_raw(saved);
    }
}

/// `vwarnc`: print `progname: format: strerror(code)` and keep `errno`.
#[cfg(target_os = "none")]
mod vwarnc {
    use super::{List, emit};
    use core::ffi::{c_char, c_int};

    crate::raven_variadic!(prefix: "", export: "warnc", target: vwarnc, named: 2);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `warnc` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vwarnc(code: c_int, format: *const c_char, list: *mut List) {
        let saved = crate::ffi::errno::get();
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, Some(code), None) };
        crate::ffi::errno::set_raw(saved);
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
mod tests {
    use super::{build_line, error_text};

    #[test]
    fn line_matches_the_donor_shape() {
        let mut out = [0u8; 128];
        let length = build_line(b"prog", Some(b"open"), Some(2), &mut out).expect("fits");
        assert_eq!(&out[..length], b"prog: open: No such file or directory\n");
    }

    #[test]
    fn line_without_a_message_keeps_the_program_and_error() {
        let mut out = [0u8; 128];
        let length = build_line(b"prog", None, Some(2), &mut out).expect("fits");
        assert_eq!(&out[..length], b"prog: No such file or directory\n");
    }

    #[test]
    fn line_without_an_error_keeps_the_message() {
        let mut out = [0u8; 128];
        let length = build_line(b"prog", Some(b"bad thing"), None, &mut out).expect("fits");
        assert_eq!(&out[..length], b"prog: bad thing\n");
    }

    #[test]
    fn line_without_a_message_or_error_is_the_program_prefix() {
        let mut out = [0u8; 32];
        let length = build_line(b"prog", None, None, &mut out).expect("fits");
        assert_eq!(&out[..length], b"prog: \n");
    }

    #[test]
    fn a_short_buffer_is_rejected() {
        let mut out = [0u8; 1];
        assert_eq!(build_line(b"prog", None, None, &mut out), None);
    }

    #[test]
    fn unknown_codes_use_the_fallback_text() {
        assert_eq!(error_text(-1), b"Unknown error");
    }
}
