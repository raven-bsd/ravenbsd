// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::ffi::CStr;

use super::*;

fn text(sig: c_int) -> Option<&'static str> {
    let pointer = sigabbrev_np(sig);
    if pointer.is_null() {
        None
    } else {
        // SAFETY: the function returns a static NUL-terminated string.
        unsafe { CStr::from_ptr(pointer) }.to_str().ok()
    }
}

#[test]
fn the_standard_abbreviations_match_the_donor_table() {
    assert_eq!(text(raven_libc_abi::signal::SIGHUP), Some("HUP"));
    assert_eq!(text(raven_libc_abi::signal::SIGSEGV), Some("SEGV"));
    assert_eq!(text(raven_libc_abi::signal::SIGUSR1), Some("USR1"));
    assert_eq!(text(raven_libc_abi::signal::SIGWINCH), Some("WINCH"));
}

#[test]
fn an_unknown_signal_is_null() {
    assert!(sigabbrev_np(-1).is_null());
    assert!(sigabbrev_np(0).is_null());
}
