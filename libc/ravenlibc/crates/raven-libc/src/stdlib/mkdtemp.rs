// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mkdtemp(3)`: create a directory under a uniquely named path.
//!
//! The contract is the BSD FreeBSD `_gettemp` directory branch (`domkdir=1, slen=0`): replace
//! a trailing six-`X` run with a secure random suffix, create the directory with mode 0700,
//! retry only on `EEXIST` while advancing the suffix, and return the template or `NULL` with
//! `errno`. A template without the six-`X` tail is created literally, as the donor does for
//! `slen=0`; an empty template is `EINVAL`. The suffix comes from the existing K611 secure
//! `random_suffix` seam, which draws six characters uniformly from the donor `padchar` alphabet.
#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)] // fixed six-byte tail.

use raven_libc_abi::errno::{EEXIST, EINVAL};
use raven_libc_platform::Errno as PlatformErrno;

#[cfg(target_os = "none")]
use core::ffi::c_char;

#[cfg(target_os = "none")]
use raven_libc_stdio::traits::SysFile;

#[cfg(target_os = "none")]
use crate::ffi::env::ShellEnv;

const MAX_TRIES: usize = 10_000;
const MODE: u32 = 0o700;

/// The FreeBSD `_gettemp` directory rule: randomize a six-`X` tail, else create the literal
/// path; retry a collision with the next suffix and report any other error immediately.
fn mkdtemp_impl<F, R>(
    template: &mut [u8],
    mkdir: &mut F,
    random: &mut R,
) -> Result<(), PlatformErrno>
where
    F: FnMut(&[u8], u32) -> Result<(), PlatformErrno>,
    R: FnMut(&mut [u8; 6]),
{
    if template.is_empty() {
        return Err(PlatformErrno(EINVAL as u16));
    }
    let randomize = template.len() >= 6
        && template[template.len() - 6..]
            .iter()
            .all(|byte| *byte == b'X');
    if !randomize {
        return mkdir(template, MODE);
    }
    let start = template.len() - 6;
    let mut attempt = 0usize;
    while attempt < MAX_TRIES {
        let mut suffix = [0u8; 6];
        random(&mut suffix);
        template[start..].copy_from_slice(&suffix);
        match mkdir(template, MODE) {
            Ok(()) => return Ok(()),
            Err(error) if i32::from(error.0) == EEXIST => attempt += 1,
            Err(error) => return Err(error),
        }
    }
    Err(PlatformErrno(EEXIST as u16))
}

/// `mkdtemp`: create the directory named by a six-trailing-`X` template.
///
/// # Safety
/// `template` is a writable NUL-terminated string.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkdtemp(template: *mut c_char) -> *mut c_char {
    if template.is_null() {
        crate::ffi::errno::set_platform(PlatformErrno(EINVAL as u16));
        return core::ptr::null_mut();
    }
    // SAFETY: the caller's NUL-terminated string; the walk enforces the kernel path limits.
    let path = match unsafe { crate::ffi::cstr::checked_path(template) } {
        Ok(path) => path,
        Err(error) => {
            crate::ffi::errno::set(error);
            return core::ptr::null_mut();
        }
    };
    let length = path.len();
    // SAFETY: `checked_path` read the same `length` bytes from the caller's buffer and the
    // caller owns it as writable; `mkdtemp_impl` never writes past `length`.
    let bytes = unsafe { core::slice::from_raw_parts_mut(template.cast::<u8>(), length) };
    let mut mkdir = |path: &[u8], mode: u32| crate::ffi::platform::global().mkdir(path, mode);
    let mut random = |out: &mut [u8; 6]| <ShellEnv as SysFile>::random_suffix(&ShellEnv, out);
    match mkdtemp_impl(bytes, &mut mkdir, &mut random) {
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
#[path = "mkdtemp_ut.rs"]
mod tests;
