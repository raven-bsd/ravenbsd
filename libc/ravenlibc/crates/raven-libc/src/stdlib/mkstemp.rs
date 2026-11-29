// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mkstemp(3)`.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{EEXIST, EINVAL, Errno};
use raven_libc_abi::generated::fcntl::{O_CREAT, O_EXCL, O_RDWR};
use raven_libc_platform::Errno as PlatformErrno;
use raven_libc_stdio::traits::SysFile;

use crate::ffi::env::ShellEnv;

const MAX_TRIES: usize = 10_000;
const OPEN_FLAGS: u32 = (O_RDWR | O_CREAT | O_EXCL) as u32;

/// The FreeBSD `_gettemp` template rule: randomize only a six-`X` tail; otherwise open the
/// literal path exclusively. A literal collision is `EEXIST`, never `EINVAL`.
fn mkstemp_impl<F, R>(
    template: &mut [u8],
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
        return open(template, OPEN_FLAGS, 0o600);
    }
    let start = template.len() - 6;
    let mut attempt = 0usize;
    while attempt < MAX_TRIES {
        let mut suffix = [0u8; 6];
        random(&mut suffix);
        template[start..].copy_from_slice(&suffix);
        match open(template, OPEN_FLAGS, 0o600) {
            Ok(fd) => return Ok(fd),
            Err(error) if i32::from(error.0) == EEXIST => attempt += 1,
            Err(error) => return Err(error),
        }
    }
    Err(PlatformErrno(EEXIST as u16))
}

/// `mkstemp`: replace a six-trailing-`X` template, or open a literal template exclusively.
///
/// # Safety
/// `template` is a writable NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkstemp(template: *mut c_char) -> c_int {
    if template.is_null() {
        return crate::ffi::ret::int(Err(Errno(EINVAL as u16)));
    }
    let mut length = 0usize;
    // SAFETY: the caller's NUL-terminated string.
    while unsafe { *template.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: the caller's writable string; the slice excludes the NUL and `mkstemp_impl`
    // never writes past it.
    let bytes = unsafe { core::slice::from_raw_parts_mut(template.cast::<u8>(), length) };
    let mut open =
        |path: &[u8], flags: u32, mode: u32| crate::ffi::platform::global().open(path, flags, mode);
    let mut random = |out: &mut [u8; 6]| <ShellEnv as SysFile>::random_suffix(&ShellEnv, out);
    match mkstemp_impl(bytes, &mut open, &mut random) {
        Ok(fd) => fd,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            -1
        }
    }
}

#[cfg(test)]
#[path = "mkstemp_ut.rs"]
mod tests;
