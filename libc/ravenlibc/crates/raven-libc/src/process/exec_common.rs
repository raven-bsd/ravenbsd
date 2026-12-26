// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The `exec` common path: argument validation, the current environment, the `PATH` search of
//! C53's `exec_path` and the one request. `execve`/`execv`/`execvp`/`execvpe` differ only in
//! the three inputs this module takes.

use core::ffi::c_int;

use raven_libc_abi::errno::{EFAULT, Errno};
use raven_libc_platform::{RealSys, fd::OfdRef};

/// The current `environ` as owned argument strings.
pub(crate) fn current_envp() -> Result<alloc::vec::Vec<alloc::vec::Vec<u8>>, Errno> {
    // SAFETY: `environ` is C61's NULL-terminated environment array.
    let pointer = unsafe { core::ptr::read(&raw const crate::stdlib::environ::environ) };
    // SAFETY: the array contract is the C `char *const[]` contract.
    unsafe { crate::ffi::argv::collect(pointer.cast()) }
}

/// The `PATH` value of the current environment.
pub(crate) fn path_env() -> Option<&'static [u8]> {
    crate::stdlib::env_support::get(b"PATH")
}

/// Execute `path` with the given arrays; `search` walks `PATH` first.
///
/// `image` pins the selected OFD even if the public fd closes or is reused.
pub(crate) fn run(
    path: &[u8],
    argv: alloc::vec::Vec<alloc::vec::Vec<u8>>,
    envp: alloc::vec::Vec<alloc::vec::Vec<u8>>,
    image: Option<&OfdRef<'_, RealSys, crate::ffi::platform::ShellLock>>,
    search: bool,
) -> c_int {
    let backend = crate::ffi::procbackend::backend();
    let platform = crate::ffi::platform::global();
    let cwd = match platform.try_cwd() {
        Ok(cwd) => cwd,
        Err(error) => return crate::ffi::ret::int(Err(Errno(error.0))),
    };
    let mut envp = envp;
    // Replace stale stdio and fd-map entries with one snapshot of the live descriptor table.
    const FDMAP: &[u8] = raven_libc_platform::fd::inherit::ENV_NAME;
    envp.retain(|row| {
        !(row.starts_with(b"RSH_FD0=")
            || row.starts_with(b"RSH_FD1=")
            || row.starts_with(b"RSH_FD2=")
            || row
                .strip_prefix(FDMAP)
                .is_some_and(|suffix| suffix.starts_with(b"=")))
    });
    let fd = image.map(|file| file.handle().0);
    let result = platform.with_exec_fds(
        image,
        || crate::socket::sync_exec_meta().map_err(|error| raven_libc_platform::Errno(error.0)),
        |inheritance, close, unlock| {
            envp.try_reserve(inheritance.len())
                .map_err(|_| raven_libc_proc::errors::ENOMEM)?;
            envp.extend(inheritance);
            if !search {
                let value = crate::ffi::map_proc::exec(
                    &backend,
                    &cwd,
                    path,
                    &argv,
                    &envp,
                    fd,
                    (close, unlock),
                );
                return Err(value);
            }
            let mut diag = |_message: &[u8]| {};
            raven_libc_proc::exec_path::search_path(
                path,
                path_env(),
                b"execvp",
                &mut |attempt| {
                    let fallback;
                    let (candidate, final_argv) = if attempt.shell_fallback {
                        fallback = raven_libc_proc::exec_path::script_argv(&argv, attempt.path)?;
                        (b"/usr/bin/sh".as_slice(), &fallback)
                    } else {
                        (attempt.path, &argv)
                    };
                    let value = crate::ffi::map_proc::exec(
                        &backend,
                        &cwd,
                        candidate,
                        final_argv,
                        &envp,
                        fd,
                        (close, unlock),
                    );
                    Err(value)
                },
                &mut diag,
            )
        },
    );
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(value)) => crate::ffi::ret::int(Err(crate::ffi::map_proc::error(value))),
        Err(error) => crate::ffi::ret::int(Err(Errno(error.0))),
    }
}

/// The `EFAULT` value as the shell's error type.
pub(crate) fn fault() -> Errno {
    Errno(EFAULT as u16)
}
