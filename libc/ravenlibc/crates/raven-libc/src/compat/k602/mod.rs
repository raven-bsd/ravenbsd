// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! K602 compatibility exports, split so each archive member carries at most four global
//! text symbols (the `mkmap` K4 contract). Operations without a Raven kernel primitive return
//! the documented unsupported error; they never report success.

use core::ffi::c_int;

use raven_libc_platform::Errno;

#[repr(C)]
pub struct Utimbuf {
    pub actime: i64,
    pub modtime: i64,
}

pub(crate) fn fail(error: Errno) -> c_int {
    crate::ffi::errno::set_platform(error);
    -1
}

pub(crate) fn unsupported() -> c_int {
    fail(Errno::EOPNOTSUPP)
}

pub(crate) fn enosys() -> c_int {
    fail(Errno::ENOSYS)
}

pub(crate) fn xattr_unsupported() -> isize {
    unsupported() as isize
}

#[path = "tls_get_addr.rs"]
mod linux1;
#[path = "utime.rs"]
mod misc1;
#[path = "libc_calloc.rs"]
mod misc2;
#[path = "getloadavg.rs"]
mod misc3;
#[path = "crypt_checkpass.rs"]
mod misc4;
#[path = "raven_tls_set_get_addr.rs"]
mod misc5;
#[path = "getxattr.rs"]
mod xattr1;
#[path = "llistxattr.rs"]
mod xattr2;
#[path = "flistxattr.rs"]
mod xattr3;

pub(crate) use misc4::vasprintf;
