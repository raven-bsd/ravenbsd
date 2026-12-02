// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `sigsetmask(3)`: the FreeBSD/NetBSD `compat-43` wrapper over `sigprocmask`.
//!
//! Transpiled from `freebsd:lib/libc/compat-43/sigcompat.c` and
//! `netbsd:lib/libc/compat-43/sigcompat.c`: the legacy mask is the low 32 bits of the signal
//! set; `SIG_SETMASK` replaces the mask and the call returns the previous mask (or the error).

use core::ffi::c_int;

use raven_libc_abi::generated::signal::SIG_SETMASK;
use raven_libc_signal::SigSet;

#[cfg(target_os = "none")]
use super::sigvec::{RealOps, SignalOps};
#[cfg(all(test, not(target_os = "none")))]
use crate::sigvec_host::SignalOps;

/// `sigsetmask` over an arbitrary signal seam.
pub(crate) fn sigsetmask_from<O: SignalOps>(ops: &O, mask: c_int) -> c_int {
    let mut set = SigSet::empty();
    set.0[0] = (mask as u32) as u64;
    let mut old = SigSet::empty();
    let result = ops.sigprocmask(SIG_SETMASK, &set, &mut old);
    if result != 0 {
        return result;
    }
    (old.0[0] as u32) as c_int
}

/// `sigsetmask`: set the legacy 32-bit mask and return the previous one.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn sigsetmask(mask: c_int) -> c_int {
    sigsetmask_from(&RealOps, mask)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks
)]
#[path = "sigsetmask_ut.rs"]
mod tests;
