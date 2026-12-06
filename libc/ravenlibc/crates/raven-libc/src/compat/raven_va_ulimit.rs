// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `ulimit`: the musl `src/legacy/ulimit.c` contract over the Raven rlimit syscalls.

use core::ffi::{c_int, c_long, c_void};

use raven_libc_abi::errno::{EINVAL, Errno};
use raven_libc_abi::generated::resource::RLIMIT_FSIZE;
use raven_libc_abi::structs::Rlimit;

use crate::va::VaReader;

/// `UL_GETFSIZE`, from the musl `ulimit.h` contract.
const UL_GETFSIZE: c_int = 1;
/// `UL_SETFSIZE`, from the musl `ulimit.h` contract.
const UL_SETFSIZE: c_int = 2;

/// `ulimit(cmd, ...)`.
///
/// # Safety
/// The C59 trampoline built `list`; a `UL_SETFSIZE` call supplies one `long`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __raven_va_ulimit(cmd: c_int, list: *mut c_void) -> c_long {
    match cmd {
        UL_GETFSIZE => {
            let mut limit = Rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: `limit` is a live writable record.
            if unsafe { crate::process::getrlimit::getrlimit(RLIMIT_FSIZE, &mut limit) } != 0 {
                return -1;
            }
            (limit.rlim_cur / 512) as c_long
        }
        UL_SETFSIZE => {
            let mut values = unsafe { crate::stdio::va::reader(list.cast()) };
            let argument = values.next_u64() as c_long;
            let blocks = u64::try_from(argument).unwrap_or(0);
            let value = Rlimit {
                rlim_cur: blocks.saturating_mul(512),
                rlim_max: blocks.saturating_mul(512),
            };
            // SAFETY: `value` is a live two-word limit record.
            if unsafe { crate::process::setrlimit::setrlimit(RLIMIT_FSIZE, &value) } != 0 {
                return -1;
            }
            argument
        }
        _ => crate::ffi::ret::long(Err(Errno(EINVAL as u16))),
    }
}

crate::raven_variadic!(
    prefix: "",
    export: "ulimit",
    target: __raven_va_ulimit,
    named: 1
);

#[cfg(test)]
#[path = "package_compat_ut.rs"]
mod tests;
