// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `sigvec(3)`: the FreeBSD/NetBSD `compat-43` wrapper over `sigaction`.
//!
//! Transpiled from `freebsd:lib/libc/compat-43/sigcompat.c` and
//! `netbsd:lib/libc/compat-43/sigcompat.c`: the legacy `struct sigvec` carries a 32-bit
//! signal mask, `SV_INTERRUPT` is the same bit as `SA_RESTART` with the opposite sense, and
//! the wrapper XORs that bit in both directions. The legacy struct is defined here because the
//! C header is outside this ticket.

use core::ffi::{c_int, c_void};
use core::ptr;

use raven_libc_abi::generated::signal::SA_RESTART;
use raven_libc_abi::structs::{Sigaction, SigsetT};
use raven_libc_signal::SigSet;

/// The legacy `struct sigvec` layout of `<signal.h>` (`sv_handler`, 32-bit `sv_mask`, flags).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SigVec {
    /// `SV_INTERRUPT`-style handler (`SIG_DFL`, `SIG_IGN` or a function pointer).
    pub sv_handler: *mut c_void,
    /// The legacy 32-bit signal mask.
    pub sv_mask: c_int,
    /// `SV_*` flags; `SV_INTERRUPT` is `SA_RESTART` with the opposite sense.
    pub sv_flags: c_int,
}

const _: () = assert!(core::mem::size_of::<SigVec>() == 16);
const _: () = assert!(core::mem::offset_of!(SigVec, sv_handler) == 0);
const _: () = assert!(core::mem::offset_of!(SigVec, sv_mask) == 8);
const _: () = assert!(core::mem::offset_of!(SigVec, sv_flags) == 12);

/// The two signal primitives the compatibility wrappers need.
pub(crate) trait SignalOps {
    /// Install or query an action.
    fn sigaction(&self, signo: c_int, new: *const Sigaction, old: *mut Sigaction) -> c_int;
    /// Change the signal mask.
    fn sigprocmask(&self, how: c_int, set: *const SigSet, old: *mut SigSet) -> c_int;
}

/// The real C `sigaction`/`sigprocmask` path.
#[cfg(target_os = "none")]
pub(crate) struct RealOps;

#[cfg(target_os = "none")]
impl SignalOps for RealOps {
    fn sigaction(&self, signo: c_int, new: *const Sigaction, old: *mut Sigaction) -> c_int {
        // SAFETY: the caller's C sigaction contract.
        unsafe { super::sigaction::sigaction(signo, new, old) }
    }

    fn sigprocmask(&self, how: c_int, set: *const SigSet, old: *mut SigSet) -> c_int {
        // SAFETY: the caller's C sigprocmask contract.
        unsafe { super::sigprocmask::sigprocmask(how, set, old) }
    }
}

/// `sigvec` over an arbitrary signal seam.
///
/// # Safety
/// `sv` is NULL or a readable `SigVec`; `osv` is NULL or a writable `SigVec`.
pub(crate) unsafe fn sigvec_from<O: SignalOps>(
    ops: &O,
    signo: c_int,
    sv: *const SigVec,
    osv: *mut SigVec,
) -> c_int {
    let mut action = Sigaction::ZERO;
    let new = if sv.is_null() {
        ptr::null()
    } else {
        // SAFETY: the caller's readable sigvec.
        let value = unsafe { &*sv };
        action.sa_handler = value.sv_handler;
        action.sa_mask = SigsetT::ZERO;
        action.sa_mask.bytes[0] = (value.sv_mask as u32) as u64;
        action.sa_flags = value.sv_flags ^ SA_RESTART;
        &action as *const Sigaction
    };
    let mut old = Sigaction::ZERO;
    let old_ptr = if osv.is_null() {
        ptr::null_mut()
    } else {
        &mut old as *mut Sigaction
    };
    let result = ops.sigaction(signo, new, old_ptr);
    if result == 0 && !osv.is_null() {
        // SAFETY: the caller's writable sigvec.
        let out = unsafe { &mut *osv };
        out.sv_handler = old.sa_handler;
        out.sv_mask = (old.sa_mask.bytes[0] as u32) as c_int;
        out.sv_flags = old.sa_flags ^ SA_RESTART;
    }
    result
}

/// `sigvec`: install or query a legacy action.
///
/// # Safety
/// `sv` is NULL or a readable `struct sigvec`; `osv` is NULL or writable.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigvec(signo: c_int, sv: *const SigVec, osv: *mut SigVec) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { sigvec_from(&RealOps, signo, sv, osv) }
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
#[path = "sigvec_ut.rs"]
mod tests;
