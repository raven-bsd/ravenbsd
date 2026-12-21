// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `sigtimedwait(3)`.
use core::ffi::c_int;
use raven_libc_abi::structs::{SiginfoT, Timespec};
use raven_libc_signal::kernel::SysKernel;
use raven_libc_signal::{SigSet, wait};
/// Wait for a pending signal with an optional timeout.
///
/// # Safety
/// `set` is readable; `info`/`timeout` are NULL or writable/readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigtimedwait(
    set: *const SigSet,
    info: *mut SiginfoT,
    timeout: *const Timespec,
) -> c_int {
    if set.is_null() {
        return -1;
    }
    let info = if info.is_null() {
        None
    } else {
        // SAFETY: info is non-NULL when Some and writable for one siginfo_t.
        Some(unsafe { &mut *info })
    };
    let timeout = if timeout.is_null() {
        None
    } else {
        // SAFETY: timeout is non-NULL when Some and readable for one timespec.
        Some(unsafe { *timeout })
    };
    // SAFETY: the caller supplies a live signal set, disjoint from the optional output.
    match wait::sigtimedwait(&SysKernel, unsafe { &*set }, info, timeout) {
        // SAFETY: set is non-NULL after the check; the caller provides a valid sigset_t.
        Ok(sig) => sig,
        Err(error) => {
            crate::ffi::errno::set(error);
            -1
        }
    }
}
