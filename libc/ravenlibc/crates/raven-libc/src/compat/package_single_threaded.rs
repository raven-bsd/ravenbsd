// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `__libc_single_threaded`: the process starts with no threads.

use core::ffi::c_char;

/// The C-ABI shell starts with no threads.
#[unsafe(no_mangle)]
pub static mut __libc_single_threaded: c_char = 0;
