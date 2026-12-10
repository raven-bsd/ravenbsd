// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `endutent` C-ABI export (the legacy spelling).

/// `endutent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn endutent() {
    // SAFETY: the C utmp state is the donor's process-wide stream.
    unsafe { super::utmpx_state::db() }
        .legacy
        .end(&mut super::utmpx_state::RealUtmpIo);
}
