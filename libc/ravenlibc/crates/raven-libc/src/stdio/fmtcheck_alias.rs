// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2000 The NetBSD Foundation, Inc.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `fmtcheck`: the public BSD name over [`crate::stdio::fmtcheck::__fmtcheck`].
//!
//! The implementation and its donor notice live in `fmtcheck.rs`; this file is
//! kept separate so the archive has one public text symbol per member.

use core::ffi::c_char;

/// `fmtcheck`: return `f1` when the two format strings agree, otherwise `f2`.
///
/// # Safety
/// Both non-NULL pointers are NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fmtcheck(f1: *const c_char, f2: *const c_char) -> *const c_char {
    // SAFETY: the same pointer contract as `__fmtcheck`.
    unsafe { super::fmtcheck::__fmtcheck(f1, f2) }
}
