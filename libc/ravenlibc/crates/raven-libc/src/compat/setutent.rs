// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `setutent` C-ABI export (the legacy spelling).

/// `setutent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setutent() {
    // SAFETY: the C utmp state is the donor's process-wide stream.
    unsafe { super::utmpx_state::db() }.legacy.setutent();
}
