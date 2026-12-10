// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

#[test]
fn a_valid_request_is_the_explicit_unsupported_answer() {
    crate::ffi::errno::set_raw(0);
    // SAFETY: the address is a NULL hint.
    let result = unsafe { shmat(1, core::ptr::null(), 0) };
    assert_eq!(result, usize::MAX as *mut c_void);
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::ENOSYS);
}
