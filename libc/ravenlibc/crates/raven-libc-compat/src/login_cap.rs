// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `login_cap` and `auth_*` compatibility answers.
//!
//! FreeBSD `lib/libutil/login_cap.c` returns the caller's default from
//! `login_getcapbool` when the class is absent or has no capability handle, and
//! `lib/libutil/login_ok.c` returns 1 (allow) from `auth_hostok`/`auth_timeok`
//! when the class is absent or the host/time inputs are empty. Raven has no
//! `/etc/login.conf` database and no `login_getclass`, so this libc cannot
//! build a valid `login_cap_t`; the exports keep the donor's no-database
//! answers instead of inventing a class or denying a login the donor would
//! allow. `login_getpwclass` has no class to find, so it returns NULL.

use core::ffi::c_void;

/// `login_getcapbool`: the caller's default.
#[must_use]
pub fn login_getcapbool(_class_present: bool, _capability: &[u8], default: i32) -> i32 {
    default
}

/// `login_getpwclass`: no database class.
#[must_use]
pub fn login_getpwclass(_class_present: bool) -> *mut c_void {
    core::ptr::null_mut()
}

/// `auth_hostok`: the donor's allow default.
#[must_use]
pub fn auth_hostok(_class_present: bool, _host: &[u8], _ip: &[u8]) -> i32 {
    1
}

/// `auth_timeok`: the donor's allow default.
#[must_use]
pub fn auth_timeok(_class_present: bool, _when: i64) -> i32 {
    1
}

#[cfg(test)]
#[path = "login_cap_ut.rs"]
mod tests;
