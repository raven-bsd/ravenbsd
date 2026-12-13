// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login` C-ABI export (NetBSD `lib/libutil/login.c`).

use core::ffi::c_void;

/// `login`.
///
/// # Safety
/// `ut` is NULL or points to the caller's readable `struct utmp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login(ut: *const c_void) {
    // SAFETY: the C contract supplies NULL or a readable utmp; the decoder copies it.
    let Some(record) = (unsafe { super::utmpx_state::utmp(ut) }) else {
        return;
    };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    database.login(&mut super::utmpx_state::RealUtmpIo, record);
}
