// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `tempnam(3)`.
//!
//! Transpiled from FreeBSD `lib/libc/stdio/tempnam.c`
//! (`freebsd=133344405f532bd54ff3629a77d4c4e062f01fdb`): the search order is
//! `TMPDIR`, the caller's `dir`, `P_tmpdir`, `_PATH_TMP`; the default prefix is
//! `tmp.`; each base is joined with one separator and a six-character random
//! tail; the first name no file holds is returned in malloc'd storage. The
//! donor calls `_mktemp`, whose existence check is the same one `mktemp` uses
//! here, so the collision loop is shared through the `exists` closure.
#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)] // bounded path buffer.

use alloc::vec::Vec;
#[cfg(target_os = "none")]
use core::ffi::c_char;

#[cfg(target_os = "none")]
use raven_libc_abi::errno::ENOENT;
use raven_libc_platform::Errno as PlatformErrno;

/// The largest path the C API accepts.
const PATH_MAX: usize = 1024;
/// The donor's candidate count per base.
const MAXTRIES: usize = 100;
/// The donor's default prefix.
#[cfg(target_os = "none")]
const DEFAULT_PREFIX: &[u8] = b"tmp.";
/// `P_tmpdir`.
#[cfg(target_os = "none")]
const P_TMPDIR: &[u8] = b"/tmp";
/// `_PATH_TMP`.
#[cfg(target_os = "none")]
const PATH_TMP: &[u8] = b"/tmp/";

/// Join `dir`, one separator, `prefix` and `suffix` into `out`, returning the length.
#[must_use]
pub fn compose_path(dir: &[u8], prefix: &[u8], suffix: &[u8], out: &mut [u8]) -> Option<usize> {
    let separator = usize::from(dir.last() != Some(&b'/'));
    let length = dir
        .len()
        .checked_add(separator)?
        .checked_add(prefix.len())?
        .checked_add(suffix.len())?;
    if length > out.len() {
        return None;
    }
    let mut position = 0usize;
    out.get_mut(..dir.len())?.copy_from_slice(dir);
    position = position.checked_add(dir.len())?;
    if separator == 1 {
        *out.get_mut(position)? = b'/';
        position = position.checked_add(1)?;
    }
    let prefix_end = position.checked_add(prefix.len())?;
    out.get_mut(position..prefix_end)?.copy_from_slice(prefix);
    let suffix_end = prefix_end.checked_add(suffix.len())?;
    out.get_mut(prefix_end..suffix_end)?.copy_from_slice(suffix);
    Some(suffix_end)
}

/// Try each base in order and return the first free candidate.
pub fn tempnam_impl<F, R>(
    dirs: &[&[u8]],
    prefix: &[u8],
    exists: &mut F,
    random: &mut R,
) -> Option<Vec<u8>>
where
    F: FnMut(&[u8]) -> Result<bool, PlatformErrno>,
    R: FnMut(&mut [u8; 6]),
{
    let mut buffer = [0u8; PATH_MAX];
    for dir in dirs {
        'tries: for _ in 0..MAXTRIES {
            let mut suffix = [0u8; 6];
            random(&mut suffix);
            let length = compose_path(dir, prefix, &suffix, &mut buffer)?;
            match exists(buffer.get(..length)?) {
                Ok(false) => return Some(buffer.get(..length)?.to_vec()),
                Ok(true) => {}
                Err(_) => break 'tries,
            }
        }
    }
    None
}

/// `tempnam`.
///
/// # Safety
/// `dir` and `prefix` are NULL or NUL terminated.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tempnam(dir: *const c_char, prefix: *const c_char) -> *mut c_char {
    let prefix = if prefix.is_null() {
        DEFAULT_PREFIX
    } else {
        // SAFETY: the caller's NUL-terminated prefix.
        unsafe { crate::ffi::cstr::slice(prefix) }
    };
    let direction = if dir.is_null() {
        None
    } else {
        // SAFETY: the caller's NUL-terminated directory.
        Some(unsafe { crate::ffi::cstr::slice(dir) })
    };
    let mut bases: Vec<&[u8]> = Vec::with_capacity(4);
    if let Some(tmpdir) = crate::stdlib::env_support::get(b"TMPDIR") {
        if !tmpdir.is_empty() {
            bases.push(tmpdir);
        }
    }
    if let Some(direction) = direction {
        bases.push(direction);
    }
    bases.push(P_TMPDIR);
    bases.push(PATH_TMP);
    let mut exists = |path: &[u8]| match crate::ffi::platform::global().lstat(path) {
        Ok(_) => Ok(true),
        Err(error) if error == PlatformErrno(ENOENT as u16) => Ok(false),
        Err(error) => Err(error),
    };
    let mut random = |out: &mut [u8; 6]| {
        <crate::ffi::env::ShellEnv as raven_libc_stdio::traits::SysFile>::random_suffix(
            &crate::ffi::env::ShellEnv,
            out,
        )
    };
    let Some(path) = tempnam_impl(&bases, prefix, &mut exists, &mut random) else {
        crate::ffi::errno::set_platform(PlatformErrno(ENOENT as u16));
        return core::ptr::null_mut();
    };
    let length = path.len().saturating_add(1);
    // SAFETY: the shell allocator returns `length` writable bytes.
    let pointer = unsafe { crate::malloc::abi_alloc(length) };
    if pointer.is_null() {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno::from_generated(
            raven_libc_abi::errno::ENOMEM,
        ));
        return core::ptr::null_mut();
    }
    // SAFETY: the allocation is `length` bytes and `path` is shorter.
    unsafe {
        core::ptr::copy_nonoverlapping(path.as_ptr(), pointer, path.len());
        *pointer.add(path.len()) = 0;
    }
    pointer.cast::<c_char>()
}

#[cfg(test)]
#[path = "tempnam_ut.rs"]
mod tests;
