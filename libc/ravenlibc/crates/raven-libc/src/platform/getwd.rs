// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getwd(3)`: the deprecated `compat-43` spelling of `getcwd`.
//!
//! The historical contract takes no length, so it can only be safe for a `PATH_MAX` buffer and
//! it cannot report a too-long result. New code uses `getcwd`. On success the caller buffer
//! holds the path; on failure it holds the error text and the call returns NULL.

#[cfg(target_os = "none")]
use core::ffi::c_char;

/// Copy `path` into `buf` and return its length, or write `message` and return `None`.
///
/// The buffer is the caller's `PATH_MAX` block; the last byte is always a NUL.
#[cfg(test)]
pub(crate) fn getwd_into(buf: &mut [u8], path: Option<&[u8]>, message: &[u8]) -> Option<usize> {
    let selected = match path {
        Some(path) if path.len() < buf.len() => path,
        _ => {
            let take = message.len().min(buf.len().saturating_sub(1));
            let (head, tail) = buf.split_at_mut(take);
            head.copy_from_slice(message.get(..take).unwrap_or(&[]));
            if let Some(last) = tail.first_mut() {
                *last = 0;
            }
            return None;
        }
    };
    let (head, tail) = buf.split_at_mut(selected.len());
    head.copy_from_slice(selected);
    if let Some(last) = tail.first_mut() {
        *last = 0;
    }
    Some(selected.len())
}

/// `getwd`: copy the current directory into the caller's `PATH_MAX` buffer.
///
/// # Safety
/// `buf` points to at least `PATH_MAX` writable bytes.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getwd(buf: *mut c_char) -> *mut c_char {
    if buf.is_null() {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EINVAL as u16,
        ));
        return core::ptr::null_mut();
    }
    // SAFETY: the caller's PATH_MAX buffer.
    let result = unsafe { super::getcwd::getcwd(buf, raven_libc_abi::limits::PATH_MAX as usize) };
    if result.is_null() {
        let error = crate::ffi::errno::get();
        // SAFETY: the caller's PATH_MAX buffer receives the compat-43 error text.
        unsafe {
            crate::string::strerror::strerror_r(
                error,
                buf,
                raven_libc_abi::limits::PATH_MAX as usize,
            );
        }
        return core::ptr::null_mut();
    }
    result
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "getwd_ut.rs"]
mod tests;
