// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

#[test]
fn a_null_operation_array_is_efault() {
    crate::ffi::errno::set_raw(0);
    // SAFETY: the null pointer is checked before it is used.
    let result = unsafe { semop(1, core::ptr::null_mut(), 1) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::EFAULT);
}

#[test]
fn a_valid_array_is_the_explicit_unsupported_answer() {
    crate::ffi::errno::set_raw(0);
    let mut operations = [0u8; 8];
    // SAFETY: the buffer is writable and non-null; the unsupported path never reads it.
    let result = unsafe { semop(1, operations.as_mut_ptr().cast(), 1) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::ENOSYS);
}
