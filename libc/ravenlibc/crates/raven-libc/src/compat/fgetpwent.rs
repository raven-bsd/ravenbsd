// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `fgetpwent` C-ABI export: the next passwd entry from a caller `FILE`.
//!
//! The line format is the shared `raven-libc-pwd` parser; this file only owns the stream
//! read and the static C record.

use raven_libc_abi::errno::{EBADF, Errno};
use raven_libc_abi::structs::Passwd;

/// Parse one passwd stream line after removing its terminator.
fn entry_from_line(line: &[u8]) -> Option<raven_libc_pwd::Passwd> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    raven_libc_pwd::parse_passwd_line(line)
}

/// `fgetpwent`.
///
/// # Safety
/// `stream` is a live `FILE` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgetpwent(stream: *mut super::File) -> *mut Passwd {
    if stream.is_null() {
        return crate::ffi::ret::null(Errno::from_generated(EBADF));
    }
    // SAFETY: the caller's FILE pointer.
    let file: &raven_libc_stdio::File<crate::ffi::env::ShellEnv> =
        raven_libc_stdio::file_from_ptr(stream.cast());
    loop {
        let line = match raven_libc_stdio::fgetln(file) {
            Ok(line) => line,
            Err(raven_libc_stdio::Fail::Eof) => return core::ptr::null_mut(),
            Err(raven_libc_stdio::Fail::Errno(error)) => return crate::ffi::ret::null(error),
        };
        let Some(entry) = entry_from_line(&line) else {
            continue;
        };
        return crate::ffi::tcbbuf::with_area(|area| {
            match crate::ffi::tcbbuf::fill_passwd(
                &entry,
                &mut area.passwd.record,
                &mut area.passwd.buf,
            ) {
                Ok(()) => &raw mut area.passwd.record,
                Err(error) => {
                    crate::ffi::errno::set(error);
                    core::ptr::null_mut()
                }
            }
        });
    }
}

#[cfg(test)]
#[path = "fgetpwent_ut.rs"]
mod tests;
