// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `execvP(3)`: execute a file with an explicit `PATH`-style search string.
//!
//! FreeBSD `lib/libc/gen/exec.c` `execvP` is the donor: if the name contains a slash it is
//! executed directly; an empty name is `ENOENT`; otherwise each colon-separated element (an
//! empty element means `.`) is tried in order. The current environment is used, and an
//! `ENOEXEC` candidate falls back to `/usr/bin/sh` with the same argv tail.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{ENOENT, Errno};

/// Replace the image with `file`, searching the caller's `path` string.
///
/// # Safety
/// `file` and `path` are NUL-terminated strings; `argv` is a NULL-terminated string array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn execvP(
    file: *const c_char,
    path: *const c_char,
    argv: *const *const c_char,
) -> c_int {
    if file.is_null() || path.is_null() {
        return crate::ffi::ret::int(Err(crate::process::exec_common::fault()));
    }
    // SAFETY: the caller's strings and argument array.
    let (program, search) =
        unsafe { (crate::ffi::cstr::slice(file), crate::ffi::cstr::slice(path)) };
    if program.is_empty() {
        return crate::ffi::ret::int(Err(Errno::from_generated(ENOENT)));
    }
    // SAFETY: the caller's NULL-terminated argument array.
    let arguments = match unsafe { crate::ffi::argv::collect(argv) } {
        Ok(arguments) => arguments,
        Err(error) => return crate::ffi::ret::int(Err(error)),
    };
    let environment = match crate::process::exec_common::current_envp() {
        Ok(environment) => environment,
        Err(error) => return crate::ffi::ret::int(Err(error)),
    };
    let mut diag = |_message: &[u8]| {};
    let result = raven_libc_proc::exec_path::search_path(
        program,
        Some(search),
        b"execvP",
        &mut |attempt| {
            let (candidate, final_argv) = if attempt.shell_fallback {
                (
                    b"/usr/bin/sh".as_slice(),
                    raven_libc_proc::exec_path::script_argv(&arguments, attempt.path)?,
                )
            } else {
                (
                    attempt.path,
                    raven_libc_proc::exec_path::try_strings(&arguments)?,
                )
            };
            let value = crate::process::exec_common::run(
                candidate,
                final_argv,
                raven_libc_proc::exec_path::try_strings(&environment)?,
                None,
                false,
            );
            if value == -1 {
                Err(crate::ffi::errno::get())
            } else {
                Ok(value)
            }
        },
        &mut diag,
    );
    match result {
        Ok(value) => value,
        Err(error) => crate::ffi::ret::int(Err(Errno::from_generated(error))),
    }
}
