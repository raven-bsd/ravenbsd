// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `fexecve(2)`.
use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{EACCES, EBADF, Errno};
use raven_libc_abi::stat::{S_IFMT, S_IFREG, S_IXGRP, S_IXOTH, S_IXUSR};
use raven_libc_platform::OfdKind;
use raven_libc_platform::xlat::ACCMODE_MASK;

/// The `FEXEC` checks on a resolved image descriptor.
///
/// FreeBSD `sys/kern/kern_descrip.c::_fget` rejects a descriptor open for writing with `EBADF`,
/// and `sys/kern/kern_exec.c::exec_check_permissions` rejects a non-regular file and a file
/// without any execute bit with `EACCES`.
pub(crate) fn image_check(kind: OfdKind, status: u32, mode: u16) -> Option<Errno> {
    let mode = u32::from(mode);
    if status & ACCMODE_MASK != 0 {
        return Some(Errno(EBADF as u16));
    }
    if kind != OfdKind::File || mode & S_IFMT as u32 != S_IFREG as u32 {
        return Some(Errno(EACCES as u16));
    }
    if mode & (S_IXUSR | S_IXGRP | S_IXOTH) as u32 == 0 {
        return Some(Errno(EACCES as u16));
    }
    None
}

/// Execute the image open on `fd` with the caller's arrays.
///
/// # Safety
/// `argv`/`envp` are NULL-terminated string arrays.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fexecve(
    fd: c_int,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int {
    // SAFETY: the caller's two string arrays.
    let (arguments, environment) = unsafe {
        (
            crate::ffi::argv::collect(argv),
            crate::ffi::argv::collect(envp),
        )
    };
    let (arguments, environment) = match (arguments, environment) {
        (Ok(arguments), Ok(environment)) => (arguments, environment),
        (Err(error), _) | (_, Err(error)) => return crate::ffi::ret::int(Err(error)),
    };
    // Resolve the public descriptor to its open-file description and hold the counted
    // reference through the image read and the exec (FreeBSD `fgetvp_exec`). The raw fd number
    // is not a kernel handle.
    let platform = crate::ffi::platform::global();
    let reference = match platform.get(fd) {
        Ok(reference) => reference,
        Err(error) => return crate::ffi::ret::int(Err(Errno(error.0))),
    };
    let mode = match platform.fstat_ofd(&reference) {
        Ok(stat) => stat.st_mode,
        Err(error) => return crate::ffi::ret::int(Err(Errno(error.0))),
    };
    if let Some(error) = image_check(reference.kind(), reference.status(), mode) {
        return crate::ffi::ret::int(Err(error));
    }
    crate::process::exec_common::run(
        &[],
        arguments,
        environment,
        Some(reference.handle().0),
        false,
    )
}
