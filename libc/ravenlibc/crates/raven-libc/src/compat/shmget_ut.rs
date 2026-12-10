// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

#[test]
fn a_valid_request_is_the_explicit_unsupported_answer() {
    crate::ffi::errno::set_raw(0);
    // SAFETY: scalar arguments only.
    let result = unsafe { shmget(sysv::IPC_PRIVATE, 4096, 0o600) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::ENOSYS);
}
