// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `sbrk` tests.

use raven_libc_abi::errno::{ENOMEM, ENOSYS};

use super::sbrk;
use crate::ffi::{TestLock, errno};
use core::ffi::c_void;

#[test]
fn sbrk_queries_the_break_and_refuses_to_grow() {
    let _guard = TestLock::acquire();
    errno::set_raw(0);
    // SAFETY: scalar increment only; a query reaches the class-B brk.
    assert_eq!(unsafe { sbrk(0) }, (-1isize) as *mut c_void);
    assert_eq!(errno::get(), ENOSYS);
    errno::set_raw(0);
    // SAFETY: a nonzero increment is refused before the platform, musl's contract.
    assert_eq!(unsafe { sbrk(4096) }, (-1isize) as *mut c_void);
    assert_eq!(errno::get(), ENOMEM);
}
