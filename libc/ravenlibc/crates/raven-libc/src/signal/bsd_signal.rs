// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `bsd_signal`: the BSD spelling of `signal`.

use core::ffi::c_int;

/// `bsd_signal`: forward to the audited `signal` implementation.
#[unsafe(no_mangle)]
pub extern "C" fn bsd_signal(sig: c_int, handler: usize) -> usize {
    crate::signal::signal::signal(sig, handler)
}
