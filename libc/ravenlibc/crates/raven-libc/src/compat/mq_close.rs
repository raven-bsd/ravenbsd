// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_close`: drop one open queue description.

use core::ffi::c_int;

use raven_libc_abi::errno::Errno;
use raven_libc_proc::backend::ProcBackend;

use super::__raven_va_mq_open::state;
use super::__raven_va_mq_open::{forget, platform_fail};
use super::fail;

/// `mq_close`.
///
/// # Safety
/// Scalar argument only.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_close(mqd: c_int) -> c_int {
    let Some(description) = forget(mqd) else {
        return fail(Errno::from_generated(raven_libc_abi::errno::EBADF));
    };
    if description
        .matches(crate::ffi::platform::global(), mqd)
        .is_err()
    {
        return fail(Errno::from_generated(raven_libc_abi::errno::EBADF));
    }
    match state::close(
        crate::ffi::platform::global(),
        &description,
        crate::ffi::procbackend::backend().getpid(),
    ) {
        Ok(()) => 0,
        Err(error) => platform_fail(error),
    }
}
