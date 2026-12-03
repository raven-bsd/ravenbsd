// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `fgetgrent` C-ABI export: the next group entry from a caller `FILE`.
//!
//! The line format is the shared `raven-libc-pwd` parser; this file only owns the stream
//! read and the static C record.

use raven_libc_abi::errno::{EBADF, Errno};
use raven_libc_abi::structs::Group;

/// Parse one group stream line after removing its terminator.
fn entry_from_line(line: &[u8]) -> Option<raven_libc_pwd::Group> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    raven_libc_pwd::parse_group_line(line)
}

/// `fgetgrent`.
///
/// # Safety
/// `stream` is a live `FILE` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgetgrent(stream: *mut super::File) -> *mut Group {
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
            match crate::ffi::tcbbuf::fill_group(
                &entry,
                &mut area.group.record,
                &mut area.group.buf,
            ) {
                Ok(()) => &raw mut area.group.record,
                Err(error) => {
                    crate::ffi::errno::set(error);
                    core::ptr::null_mut()
                }
            }
        });
    }
}

#[cfg(test)]
#[path = "fgetgrent_ut.rs"]
mod tests;
