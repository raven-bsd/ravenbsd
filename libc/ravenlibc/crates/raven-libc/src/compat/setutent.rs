// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: C-ABI shell for the legacy setutent export (ticket K600-75).
//! `setutent` C-ABI export (ticket K600-75).

/// `setutent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setutent() {
    raven_libc_compat::utmpx::setutent();
}
