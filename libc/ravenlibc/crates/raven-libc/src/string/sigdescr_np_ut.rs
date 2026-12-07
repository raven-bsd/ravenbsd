// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::ffi::CStr;

use super::*;

fn text(sig: c_int) -> Option<&'static str> {
    let pointer = sigdescr_np(sig);
    if pointer.is_null() {
        None
    } else {
        // SAFETY: the function returns a static NUL-terminated string.
        unsafe { CStr::from_ptr(pointer) }.to_str().ok()
    }
}

#[test]
fn the_standard_descriptions_match_the_donor_table() {
    assert_eq!(text(raven_libc_abi::signal::SIGHUP), Some("Hangup"));
    assert_eq!(
        text(raven_libc_abi::signal::SIGSEGV),
        Some("Segmentation fault")
    );
    assert_eq!(
        text(raven_libc_abi::signal::SIGUSR2),
        Some("User defined signal 2")
    );
}

#[test]
fn an_unknown_signal_has_no_description() {
    assert!(sigdescr_np(-1).is_null());
    assert!(sigdescr_np(0).is_null());
}
