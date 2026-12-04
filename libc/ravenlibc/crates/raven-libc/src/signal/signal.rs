// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `signal(3)`.
use core::ffi::c_int;
use core::ptr;

use raven_libc_abi::structs::{Sigaction, SigsetT};
use raven_libc_signal::SigSet;
use raven_libc_signal::dispositions::SA_RESTART;

/// Install a handler with BSD reliable semantics.
///
/// FreeBSD's `signal` builds a `struct sigaction` with `SA_RESTART` unless `siginterrupt` cleared
/// it and calls `__libc_sigaction`; going through the same public path here means the kernel
/// disposition and libc's legacy getter mirror are the same action.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn signal(sig: c_int, handler: usize) -> usize {
    let action = Sigaction {
        sa_handler: handler as *mut core::ffi::c_void,
        sa_mask: SigsetT::ZERO,
        sa_flags: SA_RESTART as i32,
        sa_restorer: ptr::null_mut(),
    };
    let mut old = Sigaction::ZERO;
    // SAFETY: both objects are live for the call; `sigaction` copies in/out and retains neither.
    if unsafe { super::sigaction::sigaction(sig, &action, &mut old) } != 0 {
        return usize::MAX;
    }
    old.sa_handler as usize
}

/// Build the NetBSD `bsd_signal` action: `SA_RESTART` plus the signal in the mask.
///
/// Ported from NetBSD `lib/libc/gen/signal.c` `bsd_signal`: the donor builds a
/// `struct sigaction` with `SA_RESTART`, adds `sig` to `sa_mask`, calls
/// `sigaction(2)` and returns the previous handler (or `SIG_ERR`).
fn bsd_signal_action(sig: c_int, handler: usize) -> Sigaction {
    let mut mask = SigSet::empty();
    // The donor ignores sigaddset's result; sigaction rejects an invalid signal below.
    let _ = mask.add(sig);
    Sigaction {
        sa_handler: handler as *mut core::ffi::c_void,
        sa_mask: SigsetT { bytes: mask.0 },
        sa_flags: SA_RESTART as i32,
        sa_restorer: ptr::null_mut(),
    }
}

/// `bsd_signal(3)`: install a handler with BSD reliable semantics.
///
/// NetBSD's `bsd_signal` is the explicit BSD implementation: `SA_RESTART`, the
/// signal masked during its own handler, and no reset. GNU make's gnulib signal
/// module references it, so the symbol must exist in the shared libc.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn bsd_signal(sig: c_int, handler: usize) -> usize {
    let action = bsd_signal_action(sig, handler);
    let mut old = Sigaction::ZERO;
    // SAFETY: both objects are live for the call; `sigaction` copies in/out and retains neither.
    if unsafe { super::sigaction::sigaction(sig, &action, &mut old) } != 0 {
        return usize::MAX;
    }
    old.sa_handler as usize
}

#[cfg(test)]
#[path = "signal_ut.rs"]
mod tests;
