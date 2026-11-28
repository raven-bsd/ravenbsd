// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Host tests for the `mkfifo` export body (S752-9).

use super::*;

fn path() -> *const c_char {
    b"/tmp/raven-fifo\0".as_ptr().cast::<c_char>()
}

#[test]
fn forwards_to_mkfifoat_at_fdcwd() {
    let path = path();
    let mut seen = None;
    let code = forward_mkfifo(path, 0o666, |dirfd, got, mode| {
        seen = Some((dirfd, got, mode));
        0
    });
    assert_eq!(code, 0);
    let (dirfd, got, mode) = seen.expect("mkfifoat was called");
    assert_eq!(dirfd, raven_libc_abi::fcntl::AT_FDCWD);
    assert_eq!(got, path);
    assert_eq!(mode, 0o666);
}

#[test]
fn a_null_path_is_efault_without_a_call() {
    let code = forward_mkfifo(core::ptr::null(), 0o666, |_, _, _| {
        panic!("mkfifoat called for a null path")
    });
    assert_eq!(code, -1);
    assert_eq!(crate::ffi::errno::get(), i32::from(EFAULT));
}

#[test]
fn the_entry_point_result_is_passed_through() {
    let code = forward_mkfifo(path(), 0o600, |_, _, _| -17);
    assert_eq!(code, -17);
}
