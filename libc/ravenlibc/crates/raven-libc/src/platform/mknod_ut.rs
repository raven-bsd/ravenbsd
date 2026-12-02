// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Host tests for the `mknod` export body (S752-9).

use super::*;

fn path() -> *const c_char {
    c"/tmp/raven-node".as_ptr()
}

#[test]
fn forwards_to_mknodat_at_fdcwd() {
    let path = path();
    let mut seen = None;
    let code = forward_mknod(path, 0o020666, 0x0103, |dirfd, got, mode, dev| {
        seen = Some((dirfd, got, mode, dev));
        0
    });
    assert_eq!(code, 0);
    assert_eq!(
        seen,
        Some((raven_libc_abi::fcntl::AT_FDCWD, path, 0o020666, 0x0103))
    );
}

#[test]
fn a_large_device_number_is_forwarded_unchanged() {
    let dev = u64::MAX;
    let mut seen = None;
    let code = forward_mknod(path(), 0o020000, dev, |_, _, _, got| {
        seen = Some(got);
        0
    });
    assert_eq!(code, 0);
    assert_eq!(seen, Some(dev));
}

#[test]
fn a_null_path_is_efault_without_a_call() {
    let mut called = false;
    let code = forward_mknod(core::ptr::null(), 0o020666, 0, |_, _, _, _| {
        called = true;
        0
    });
    assert_eq!(code, -1);
    assert_eq!(crate::ffi::errno::get(), EFAULT);
    assert!(!called, "mknodat called for a null path");
}

#[test]
fn the_entry_point_result_is_passed_through() {
    let code = forward_mknod(path(), 0o020666, 0, |_, _, _, _| -1);
    assert_eq!(code, -1);
}
