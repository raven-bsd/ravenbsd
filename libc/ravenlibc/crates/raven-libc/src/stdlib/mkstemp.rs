// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mkstemp(3)` and `mkostemp(3)`.
#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)] // fixed six-byte tail.

use core::ffi::c_int;

#[cfg(target_os = "none")]
use core::ffi::c_char;

use raven_libc_abi::errno::{EEXIST, EINVAL};
use raven_libc_abi::generated::fcntl::{
    O_APPEND, O_CLOEXEC, O_CLOFORK, O_CREAT, O_DIRECT, O_EXCL, O_EXLOCK, O_RDWR, O_SHLOCK, O_SYNC,
};
use raven_libc_platform::Errno as PlatformErrno;

#[cfg(target_os = "none")]
use raven_libc_stdio::traits::SysFile;

#[cfg(target_os = "none")]
use crate::ffi::env::ShellEnv;

const MAX_TRIES: usize = 10_000;
const OPEN_FLAGS: u32 = (O_RDWR | O_CREAT | O_EXCL) as u32;
/// The caller bits the FreeBSD/NetBSD `_gettemp` donor allows on top of the exclusive base.
const ALLOWED_FLAGS: u32 =
    (O_APPEND | O_DIRECT | O_SHLOCK | O_EXLOCK | O_SYNC | O_CLOEXEC | O_CLOFORK) as u32;

/// The FreeBSD `_gettemp` flag rule: only the allowed caller bits, plus `O_RDWR|O_CREAT|O_EXCL`.
///
/// # Errors
/// Any bit outside the donor's allowed set is `EINVAL`.
fn open_flags(extra: u32) -> Result<u32, PlatformErrno> {
    if extra & !ALLOWED_FLAGS != 0 {
        return Err(PlatformErrno(EINVAL as u16));
    }
    Ok(OPEN_FLAGS | extra)
}

/// The FreeBSD `_gettemp` template rule: randomize only a six-`X` tail; otherwise open the
/// literal path exclusively. A literal collision is `EEXIST`, never `EINVAL`.
fn mkstemp_impl<F, R>(
    template: &mut [u8],
    flags: u32,
    open: &mut F,
    random: &mut R,
) -> Result<c_int, PlatformErrno>
where
    F: FnMut(&[u8], u32, u32) -> Result<c_int, PlatformErrno>,
    R: FnMut(&mut [u8; 6]),
{
    let randomize = template.len() >= 6
        && template[template.len() - 6..]
            .iter()
            .all(|byte| *byte == b'X');
    if !randomize {
        return open(template, flags, 0o600);
    }
    let start = template.len() - 6;
    let mut attempt = 0usize;
    while attempt < MAX_TRIES {
        let mut suffix = [0u8; 6];
        random(&mut suffix);
        template[start..].copy_from_slice(&suffix);
        match open(template, flags, 0o600) {
            Ok(fd) => return Ok(fd),
            Err(error) if i32::from(error.0) == EEXIST => attempt += 1,
            Err(error) => return Err(error),
        }
    }
    Err(PlatformErrno(EEXIST as u16))
}

#[cfg(target_os = "none")]
unsafe fn mkstemp_inner(template: *mut c_char, flags: u32) -> c_int {
    if template.is_null() {
        return crate::ffi::ret::int(Err(raven_libc_abi::errno::Errno(EINVAL as u16)));
    }
    let mut length = 0usize;
    // SAFETY: the caller's NUL-terminated string.
    while unsafe { *template.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: the caller's writable string; the slice excludes the NUL and `mkstemp_impl`
    // never writes past it.
    let bytes = unsafe { core::slice::from_raw_parts_mut(template.cast::<u8>(), length) };
    let mut open = |path: &[u8], open_flags: u32, mode: u32| {
        crate::ffi::platform::global().open(path, open_flags, mode)
    };
    let mut random = |out: &mut [u8; 6]| <ShellEnv as SysFile>::random_suffix(&ShellEnv, out);
    match mkstemp_impl(bytes, flags, &mut open, &mut random) {
        Ok(fd) => fd,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            -1
        }
    }
}

/// `mkstemp`: replace a six-trailing-`X` template, or open a literal template exclusively.
///
/// # Safety
/// `template` is a writable NUL-terminated string.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkstemp(template: *mut c_char) -> c_int {
    // SAFETY: forwarded caller contract.
    unsafe { mkstemp_inner(template, OPEN_FLAGS) }
}

/// `mkstemp64`: the 64-bit alias of `mkstemp` (FreeBSD `stdio/mkstemp.c`).
///
/// # Safety
/// `template` is a writable NUL-terminated string.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkstemp64(template: *mut c_char) -> c_int {
    // SAFETY: forwarded caller contract.
    unsafe { mkstemp(template) }
}

/// `mkostemp`: `mkstemp` plus the caller's allowed open flags.
///
/// The file is always opened with `O_RDWR|O_CREAT|O_EXCL|oflags` and mode 0600; the donor's
/// `EINVAL` applies to a bit outside `O_APPEND|O_DIRECT|O_SHLOCK|O_EXLOCK|O_SYNC|O_CLOEXEC|O_CLOFORK`.
///
/// # Safety
/// `template` is a writable NUL-terminated string.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkostemp(template: *mut c_char, oflags: c_int) -> c_int {
    let flags = match open_flags(oflags as u32) {
        Ok(flags) => flags,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            return -1;
        }
    };
    // SAFETY: forwarded caller contract.
    unsafe { mkstemp_inner(template, flags) }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "mkstemp_ut.rs"]
mod tests;
