// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `pthread_set_name_np`: the FreeBSD spelling of `pthread_setname_np`.

use core::ffi::{c_char, c_int};

/// `pthread_set_name_np`: forward to the audited `pthread_setname_np`.
///
/// # Safety
/// `name` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_set_name_np(thread: usize, name: *const c_char) {
    let _: c_int = crate::pthread::pthread_setname_np::pthread_setname_np(thread, name);
}
