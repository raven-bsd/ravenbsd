// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mktemp(3)`: the legacy name generator.
//!
//! The contract is the BSD one: the template must end in six `X`s, the six are replaced with
//! a name nobody else currently holds, **no file is created**, and the caller gets the buffer
//! back or NULL. The check and the return are two separate steps, so the name can be taken
//! before the caller opens it; the function is compatibility-only. New code uses `mkstemp`.
#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)] // fixed six-byte suffix.

#[cfg(target_os = "none")]
use core::ffi::c_char;

#[cfg(target_os = "none")]
use raven_libc_abi::errno::ENOENT;
use raven_libc_abi::errno::{EEXIST, EINVAL};
use raven_libc_platform::Errno as PlatformErrno;

/// The FreeBSD `_gettemp` pad alphabet.
const PADCHAR: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Advance the six-`X` suffix to the next candidate; `false` when the space wraps.
fn bump(suffix: &mut [u8; 6]) -> bool {
    for index in (0..suffix.len()).rev() {
        let Some(position) = PADCHAR.iter().position(|byte| *byte == suffix[index]) else {
            suffix[index] = PADCHAR[0];
            continue;
        };
        if let Some(next) = PADCHAR.get(position + 1) {
            suffix[index] = *next;
            return true;
        }
        suffix[index] = PADCHAR[0];
    }
    false
}

/// The host-testable body: `exists` reports whether the candidate is taken.
fn mktemp_impl<F, R>(
    template: &mut [u8],
    exists: &mut F,
    random: &mut R,
) -> Result<(), PlatformErrno>
where
    F: FnMut(&[u8]) -> Result<bool, PlatformErrno>,
    R: FnMut(&mut [u8; 6]),
{
    let start = match template.len().checked_sub(6) {
        Some(start) => start,
        None => return Err(PlatformErrno(EINVAL as u16)),
    };
    if !template[start..].iter().all(|byte| *byte == b'X') {
        return Err(PlatformErrno(EINVAL as u16));
    }
    let mut suffix = [0u8; 6];
    random(&mut suffix);
    loop {
        template[start..].copy_from_slice(&suffix);
        match exists(template) {
            Ok(false) => return Ok(()),
            Ok(true) => {
                if !bump(&mut suffix) {
                    return Err(PlatformErrno(EEXIST as u16));
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// `mktemp`: replace the six trailing `X`s with a free name, without creating it.
///
/// # Safety
/// `template` is a writable NUL-terminated string.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mktemp(template: *mut c_char) -> *mut c_char {
    if template.is_null() {
        crate::ffi::errno::set_platform(PlatformErrno(EINVAL as u16));
        return core::ptr::null_mut();
    }
    let mut length = 0usize;
    // SAFETY: the caller's NUL-terminated string.
    while unsafe { *template.add(length) } != 0 {
        length = length.saturating_add(1);
    }
    // SAFETY: the caller's writable string; the slice excludes the NUL.
    let bytes = unsafe { core::slice::from_raw_parts_mut(template.cast::<u8>(), length) };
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
    match mktemp_impl(bytes, &mut exists, &mut random) {
        Ok(()) => template,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            core::ptr::null_mut()
        }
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
#[path = "mktemp_ut.rs"]
mod tests;
