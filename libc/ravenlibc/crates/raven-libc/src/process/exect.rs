// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `exect(3)`: execute with a trace stop on the first instruction.
//!
//! FreeBSD `lib/libc/gen/exect.c` calls `ptrace(PT_TRACE_ME)` and then `execve`. Raven has no
//! ptrace primitive or `PT_TRACE_ME`, so a traced exec cannot be provided without faking the
//! stop. The call fails closed with `ENOSYS`; callers that only need an exec use `execve`.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{Errno, ENOSYS};

/// Attempt a traced exec. Raven has no ptrace primitive, so this returns `-1` with `ENOSYS`.
///
/// # Safety
/// The pointers are unused; the caller contract is the `execve` array contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn exect(
    _path: *const c_char,
    _argv: *const *const c_char,
    _envp: *const *const c_char,
) -> c_int {
    crate::ffi::ret::int(Err(Errno::from_generated(ENOSYS)))
}
