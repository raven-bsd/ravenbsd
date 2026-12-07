// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login` C-ABI export. Raven has no utmp database, so the record is not
//! written; this is the established empty utmp backend.
//!
//! NetBSD `lib/libutil/login.c` writes to `_PATH_UTMP` and `_PATH_WTMP`; every
//! Raven reader is the stub that reports no entries, so the port is the no-op
//! that matches the backend.

/// `login`.
///
/// # Safety
/// `ut` is NULL or points to the caller's `struct utmp`; it is not read because
/// the utmp database is the established empty stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login(_ut: *const core::ffi::c_void) {
    raven_libc_compat::utmpx::login(&[]);
}
