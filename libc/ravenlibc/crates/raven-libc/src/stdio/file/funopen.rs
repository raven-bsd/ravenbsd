// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `funopen(3)`: the BSD cookie stream. The C ABI wrapper over the tested
//! `raven-libc-stdio` implementation (`lib/libc/stdio/funopen.c` contract).

use core::ffi::{c_char, c_int, c_void};

/// `funopen`.
///
/// # Safety
/// `cookie` is the caller's; the callbacks obey the BSD `funopen` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn funopen(
    cookie: *const c_void,
    readfn: Option<unsafe extern "C" fn(*mut c_void, *mut c_char, c_int) -> c_int>,
    writefn: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int>,
    seekfn: Option<unsafe extern "C" fn(*mut c_void, i64, c_int) -> i64>,
    closefn: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
) -> *mut c_void {
    // SAFETY: forwarded C contract.
    unsafe { super::funopen_impl(cookie, readfn, writefn, seekfn, closefn) }.cast()
}
