// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Unit tests for the C `res_search` entry.

use super::res_search;
use raven_libc_resolv::NO_RECOVERY;

#[test]
fn null_arguments_are_rejected() {
    // SAFETY: the process h_errno cell.
    unsafe { crate::netdb::h_errno::h_errno = 0 };
    // SAFETY: the wrapper checks both pointers before using them.
    let result = unsafe { res_search(core::ptr::null(), 1, 1, core::ptr::null_mut(), 0) };
    assert_eq!(result, -1);
    assert_eq!(
        crate::ffi::errno::get(),
        i32::from(raven_libc_abi::errno::Errno::EINVAL.0)
    );
    // SAFETY: the process h_errno cell.
    assert_eq!(unsafe { crate::netdb::h_errno::h_errno }, NO_RECOVERY);
}

#[test]
fn a_negative_answer_length_is_rejected() {
    let name = b"example.org\0";
    let mut answer = [0u8; 512];
    // SAFETY: the wrapper rejects a negative answer length.
    let result = unsafe { res_search(name.as_ptr().cast(), 1, 1, answer.as_mut_ptr(), -1) };
    assert_eq!(result, -1);
}
