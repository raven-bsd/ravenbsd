// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The user-database family of the C-ABI shell (C64 4.8, rows P23/X46/X47/B07): `pwd.h`,
//! `grp.h`, `shadow.h` and the `/etc/shells` cursor. Lookups go through C51's `FilesSource`
//! over [`source::ShellFiles`]; packing goes through [`crate::ffi::tcbbuf`]. Every `_r` form
//! returns `0` plus a NULL result for "not found" and `ERANGE` plus NULL for a short buffer,
//! never a partial record. `/etc/master.passwd` iteration and the `FILE`-based forms are
//! deferred with C51's missing shadow source and C60b's `FILE` layer.

pub(crate) mod cursor;
pub(crate) mod getspent;
pub(crate) mod lookup;
pub(crate) mod putpwent;
pub(crate) mod putspent;
pub(crate) mod pw_dup;
pub(crate) mod setspent;
pub(crate) mod shadow;
pub(crate) mod source;

pub(crate) mod endpwent;
pub(crate) mod getpwent;
pub(crate) mod getpwent_r;
pub(crate) mod getpwnam;
pub(crate) mod getpwnam_r;
pub(crate) mod getpwuid;
pub(crate) mod getpwuid_r;
pub(crate) mod setpassent;
pub(crate) mod setpwent;
pub(crate) mod uid_from_user;
pub(crate) mod user_from_uid;

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
mod k616_tests {
    use core::ffi::c_void;
    use std::ffi::CString;

    use raven_libc_abi::errno::EINVAL;
    use raven_libc_abi::structs::Passwd;

    #[test]
    fn pw_dup_deep_copies_strings_and_fields() {
        let name = CString::new("alice").unwrap();
        let password = CString::new("x").unwrap();
        let gecos = CString::new("Alice").unwrap();
        let directory = CString::new("/home/alice").unwrap();
        let shell = CString::new("/bin/rsh").unwrap();
        let mut source = Passwd::ZERO;
        source.pw_name = name.as_ptr() as *mut c_void;
        source.pw_passwd = password.as_ptr() as *mut c_void;
        source.pw_uid = 1000;
        source.pw_gid = 1000;
        source.pw_gecos = gecos.as_ptr() as *mut c_void;
        source.pw_dir = directory.as_ptr() as *mut c_void;
        source.pw_shell = shell.as_ptr() as *mut c_void;
        source.pw_fields = 7;

        let copy = unsafe { super::pw_dup::pw_dup(&source) };
        assert!(!copy.is_null());
        let copied = unsafe { &*copy };
        assert_eq!(copied.pw_uid, 1000);
        assert_eq!(copied.pw_gid, 1000);
        assert_eq!(copied.pw_fields, 7);
        assert_eq!(
            unsafe { crate::ffi::cstr::slice(copied.pw_name.cast()) },
            b"alice"
        );
        assert_eq!(
            unsafe { crate::ffi::cstr::slice(copied.pw_passwd.cast()) },
            b"x"
        );
        assert_eq!(
            unsafe { crate::ffi::cstr::slice(copied.pw_gecos.cast()) },
            b"Alice"
        );
        assert_eq!(
            unsafe { crate::ffi::cstr::slice(copied.pw_dir.cast()) },
            b"/home/alice"
        );
        assert_eq!(
            unsafe { crate::ffi::cstr::slice(copied.pw_shell.cast()) },
            b"/bin/rsh"
        );
        assert!(copied.pw_class.is_null());
        assert_ne!(copied.pw_name, source.pw_name);
        unsafe { crate::malloc::free::free(copy.cast()) };
    }

    #[test]
    fn pw_dup_null_is_einval() {
        let copy = unsafe { super::pw_dup::pw_dup(core::ptr::null()) };
        assert!(copy.is_null());
        assert_eq!(
            crate::ffi::errno::get(),
            i32::from(EINVAL)
        );
    }
}
