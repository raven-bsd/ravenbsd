// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::ffi::CStr;

use super::*;

fn text(errnum: c_int) -> Option<&'static str> {
    let pointer = strerrorname_np(errnum);
    if pointer.is_null() {
        None
    } else {
        // SAFETY: the function returns a static NUL-terminated string.
        unsafe { CStr::from_ptr(pointer) }.to_str().ok()
    }
}

#[test]
fn the_standard_names_match_the_abi_table() {
    assert_eq!(text(1), Some("EPERM"));
    assert_eq!(text(22), Some("EINVAL"));
    assert_eq!(text(78), Some("ENOSYS"));
}

#[test]
fn zero_and_unknown_values() {
    assert_eq!(text(0), Some("0"));
    assert_eq!(text(1000), None);
    assert_eq!(text(-1), None);
}
