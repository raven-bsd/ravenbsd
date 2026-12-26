// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the process shell helpers.

use core::ffi::c_char;
use std::ffi::CString;

use raven_libc_abi::errno::{EFAULT, ENOENT, ENOSYS};

use super::*;

#[test]
fn execvp_rejects_null_arguments() {
    let path = CString::new("/usr/bin").unwrap();
    let argument = CString::new("probe").unwrap();
    let argv = [argument.as_ptr(), core::ptr::null()];
    let result = unsafe { super::execv_p::execvP(core::ptr::null(), path.as_ptr(), argv.as_ptr()) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), i32::from(EFAULT));

    let result =
        unsafe { super::execv_p::execvP(argument.as_ptr(), core::ptr::null(), argv.as_ptr()) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), i32::from(EFAULT));
}

#[test]
fn execvp_empty_name_is_enoent() {
    let name = CString::new("").unwrap();
    let path = CString::new("/usr/bin").unwrap();
    let argument = CString::new("probe").unwrap();
    let argv = [argument.as_ptr(), core::ptr::null()];
    let result = unsafe { super::execv_p::execvP(name.as_ptr(), path.as_ptr(), argv.as_ptr()) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), i32::from(ENOENT));
}

#[test]
fn execvp_missing_program_fails() {
    let name = CString::new("k616-no-such-program").unwrap();
    let path = CString::new("/nonexistent-k616").unwrap();
    let argument = CString::new("probe").unwrap();
    let argv = [argument.as_ptr() as *const c_char, core::ptr::null()];
    let result = unsafe { super::execv_p::execvP(name.as_ptr(), path.as_ptr(), argv.as_ptr()) };
    assert_eq!(result, -1);
    assert_ne!(crate::ffi::errno::get(), 0);
}

#[test]
fn exect_fails_closed_without_ptrace() {
    let result =
        unsafe { super::exect::exect(core::ptr::null(), core::ptr::null(), core::ptr::null()) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), i32::from(ENOSYS));
}

#[test]
fn a_mask_word_maps_to_the_sigset_byte_order() {
    let mut set = [0u8; 128];
    // Signal 1 (bit 0) and signal 17 (bit 16, the first bit of byte 2).
    super::word_to_sigset((1u64 << 0) | (1u64 << 16), &mut set);
    assert_eq!(set.first().copied(), Some(1));
    assert_eq!(set.get(2).copied(), Some(1));
    assert_eq!(set.get(1).copied(), Some(0));
    assert_eq!(set.get(3).copied(), Some(0));
}

#[test]
fn an_empty_mask_word_leaves_an_empty_sigset() {
    let mut set = [0xffu8; 128];
    super::word_to_sigset(0, &mut set);
    assert_eq!(set, [0u8; 128]);
}
