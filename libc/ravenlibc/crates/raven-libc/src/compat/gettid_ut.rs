// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `gettid` ABI tests.

use raven_libc_abi::errno::EINVAL;
use raven_libc_platform::Errno;

use super::result;
use crate::ffi::{TestLock, errno};

#[test]
fn a_tid_is_returned_unchanged() {
    let _guard = TestLock::acquire();
    assert_eq!(result(Ok(7)), 7);
}

#[test]
fn a_platform_error_is_minus_one_and_errno() {
    let _guard = TestLock::acquire();
    errno::set_raw(0);
    assert_eq!(result(Err(Errno(EINVAL as u16))), -1);
    assert_eq!(errno::get(), EINVAL);
}
