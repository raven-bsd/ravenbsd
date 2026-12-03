// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: C-ABI shell for the legacy pututline export (ticket K600-75).
//! `pututline` C-ABI export (ticket K600-75).

/// `pututline`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pututline(line: *const core::ffi::c_void) -> *mut core::ffi::c_void {
    line.cast_mut()
}
