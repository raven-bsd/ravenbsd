// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `directio`: the FreeBSD `DIRECTIO_ON`/`DIRECTIO_OFF` contract over `fcntl`.

use core::ffi::c_int;

use raven_libc_abi::errno::{EINVAL, Errno};
use raven_libc_abi::fcntl::{F_GETFL, F_SETFL, O_DIRECT};

/// FreeBSD `DIRECTIO_OFF`.
const DIRECTIO_OFF: c_int = 0;
/// FreeBSD `DIRECTIO_ON`.
const DIRECTIO_ON: c_int = 1;

/// `directio`: set or clear `O_DIRECT` through `fcntl`.
#[unsafe(no_mangle)]
pub extern "C" fn directio(fd: c_int, advice: c_int) -> c_int {
    let platform = crate::ffi::platform::global();
    let current = match platform.fcntl(fd, F_GETFL, 0) {
        Ok(value) => value,
        Err(error) => return crate::ffi::ret::platform_int(Err(error)),
    };
    let direct = i64::from(O_DIRECT);
    let next = match advice {
        DIRECTIO_ON => current | direct,
        DIRECTIO_OFF => current & !direct,
        _ => {
            return crate::ffi::ret::int(Err(Errno(EINVAL as u16)));
        }
    };
    match platform.fcntl(fd, F_SETFL, next) {
        Ok(_) => 0,
        Err(error) => crate::ffi::ret::platform_int(Err(error)),
    }
}
