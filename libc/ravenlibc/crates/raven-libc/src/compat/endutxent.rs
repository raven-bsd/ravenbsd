// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `endutxent` C-ABI export.

/// `endutxent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn endutxent() {
    // SAFETY: the C utmp state is the donor's process-wide stream.
    unsafe { super::utmpx_state::db() }
        .utmpx
        .end(&mut super::utmpx_state::RealUtmpIo);
}
