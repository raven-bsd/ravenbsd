// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getlogin(3)`.
use core::ffi::c_char;

/// The session login name, or NULL when the session has no name.
///
/// NetBSD `lib/libc/gen/getlogin.c` returns NULL for an empty `s_login` and
/// NULL with the `__getlogin` errno on failure. Raven's name comes from the
/// native `PROC_GETLOGIN` call, so a missing name is empty, not `ENXIO`.
#[unsafe(no_mangle)]
pub extern "C" fn getlogin() -> *mut c_char {
    match crate::ffi::map_proc::login(&crate::ffi::procbackend::backend()) {
        Ok(name) if name.is_empty() => core::ptr::null_mut(),
        Ok(name) => crate::ffi::tcbbuf::with_area(|area| {
            crate::ffi::tcbbuf::copy_text(&mut area.login.bytes, &name)
                .unwrap_or(core::ptr::null_mut())
        }),
        Err(error) => {
            crate::ffi::errno::set(crate::ffi::map_proc::error(error));
            core::ptr::null_mut()
        }
    }
}
