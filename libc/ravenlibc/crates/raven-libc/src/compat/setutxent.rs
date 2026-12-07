// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `setutxent` C-ABI export.

/// `setutxent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setutxent() {
    // SAFETY: the C utmp state is the donor's process-wide stream.
    unsafe { super::utmpx_state::db() }.utmpx.setutxent();
}
