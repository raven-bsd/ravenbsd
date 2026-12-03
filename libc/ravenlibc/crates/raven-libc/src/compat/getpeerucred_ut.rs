// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getpeerucred` ABI tests.

use core::ptr;

use raven_libc_abi::errno::{EBADF, EFAULT};

use super::{DuplexCred, allocate, getpeerucred};
use crate::ffi::{TestLock, errno};

#[test]
fn getpeerucred_rejects_a_null_output_pointer() {
    let _guard = TestLock::acquire();
    errno::set_raw(0);
    // SAFETY: the null output pointer is the case under test.
    assert_eq!(unsafe { getpeerucred(0, ptr::null_mut()) }, -1);
    assert_eq!(errno::get(), EFAULT);
}

#[test]
fn getpeerucred_rejects_a_closed_descriptor() {
    let _guard = TestLock::acquire();
    errno::set_raw(0);
    let mut cred = ptr::null_mut();
    // SAFETY: `cred` is a writable slot and -1 is never a live descriptor.
    assert_eq!(unsafe { getpeerucred(-1, &mut cred) }, -1);
    assert_eq!(errno::get(), EBADF);
    assert!(cred.is_null());
}

#[test]
fn getpeerucred_record_carries_the_peer_identity() {
    let _guard = TestLock::acquire();
    // SAFETY: the record is the exact shape the kernel writes.
    let cred = unsafe {
        allocate(DuplexCred {
            pid: 4321,
            uid: 1000,
            gid: 1001,
        })
    };
    assert!(!cred.is_null());
    // SAFETY: `cred` is a live object from `allocate`.
    unsafe {
        assert_eq!((*cred).pid, 4321);
        assert_eq!((*cred).uid, 1000);
        assert_eq!((*cred).gid, 1001);
        crate::compat::free(cred.cast());
    }
}
