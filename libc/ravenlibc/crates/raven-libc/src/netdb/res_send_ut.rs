// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Unit tests for the C `res_send` entry.

use super::res_send;
use raven_libc_resolv::NO_RECOVERY;

#[test]
fn null_arguments_are_rejected() {
    // SAFETY: the process h_errno cell.
    unsafe { crate::netdb::h_errno::h_errno = 0 };
    let mut answer = [0u8; 512];
    // SAFETY: the wrapper checks both pointers before using them.
    let result = unsafe {
        res_send(
            core::ptr::null(),
            0,
            answer.as_mut_ptr(),
            i32::try_from(answer.len()).expect("length"),
        )
    };
    assert_eq!(result, -1);
    assert_eq!(
        crate::ffi::errno::get(),
        i32::from(raven_libc_abi::errno::Errno::EINVAL.0)
    );
    // SAFETY: the process h_errno cell.
    assert_eq!(unsafe { crate::netdb::h_errno::h_errno }, NO_RECOVERY);
}

#[test]
fn a_null_answer_is_rejected() {
    let message = [0u8; 12];
    // SAFETY: the wrapper checks the answer pointer before using it.
    let result = unsafe { res_send(message.as_ptr(), 12, core::ptr::null_mut(), 0) };
    assert_eq!(result, -1);
}

#[test]
fn an_empty_message_is_rejected() {
    let message = 0u8;
    let mut answer = [0u8; 512];
    // SAFETY: the wrapper rejects a non-positive message length.
    let result = unsafe {
        res_send(
            &message,
            0,
            answer.as_mut_ptr(),
            i32::try_from(answer.len()).expect("length"),
        )
    };
    assert_eq!(result, -1);
}
