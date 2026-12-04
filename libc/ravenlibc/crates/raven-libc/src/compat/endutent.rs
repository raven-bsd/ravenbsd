// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: C-ABI shell for the legacy endutent export (ticket K600-75).
//! `endutent` C-ABI export (ticket K600-75).

/// `endutent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn endutent() {
    raven_libc_compat::utmpx::endutent();
}
