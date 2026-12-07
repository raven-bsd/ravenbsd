// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The `login_cap_t` objects and the `/etc/login.conf` file seam.

use core::ffi::{c_char, c_int, c_void};

use raven_libc_compat::ReadFile;
use raven_libc_compat::login_cap::LoginCap;

/// The FreeBSD `struct passwd` prefix the class lookup reads (`pw_class` at
/// offset 32 on the 64-bit ABI).
#[repr(C)]
pub(crate) struct Passwd {
    pub name: *mut c_char,
    pub passwd: *mut c_char,
    pub uid: u32,
    pub gid: u32,
    pub change: i64,
    pub class: *mut c_char,
}

/// The capstr return slot (the donor's `internal_string`).
static mut CAPSTR: [u8; 4096] = [0; 4096];

/// Fetch a class from `/etc/login.conf`.
pub(crate) fn load(name: &[u8]) -> Option<LoginCap> {
    let mut files = super::getcap_state::RealFiles;
    LoginCap::load(&mut files, raven_libc_compat::login_cap::LOGIN_CONF, name).ok()
}

/// Hand a class to the caller.
pub(crate) fn into_handle(class: LoginCap) -> *mut c_void {
    alloc::boxed::Box::into_raw(alloc::boxed::Box::new(class)).cast::<c_void>()
}

/// Borrow a caller's `login_cap_t`.
///
/// # Safety
/// `pointer` is null or a handle returned by [`into_handle`].
pub(crate) unsafe fn class<'a>(pointer: *mut c_void) -> Option<&'a LoginCap> {
    if pointer.is_null() {
        None
    } else {
        // SAFETY: the caller's handle came from `into_handle`.
        Some(unsafe { &*pointer.cast::<LoginCap>() })
    }
}

/// Release a caller's `login_cap_t`.
///
/// # Safety
/// `pointer` is null or a handle returned by [`into_handle`] that was not
/// already released.
pub(crate) unsafe fn release(pointer: *mut c_void) {
    if !pointer.is_null() {
        // SAFETY: the handle was allocated by `into_handle`.
        drop(unsafe { alloc::boxed::Box::from_raw(pointer.cast::<LoginCap>()) });
    }
}

/// Copy a capability value into the shared return slot.
pub(crate) fn capstr(value: &[u8]) -> *mut c_char {
    let length = core::cmp::min(value.len(), 4095);
    // SAFETY: one process-wide slot, as the donor's `cgetstr` buffer.
    let slot = &raw mut CAPSTR;
    unsafe {
        (&mut (*slot))[..length].copy_from_slice(&value[..length]);
        (*slot)[length] = 0;
        slot.cast::<c_char>()
    }
}

/// `login_getpwclass` class selection: `pw_class`, else `root` for uid 0, else
/// the default class (FreeBSD `lib/libutil/login_cap.c`).
///
/// # Safety
/// `passwd` is null or the caller's `struct passwd`.
pub(crate) unsafe fn pwclass_name(passwd: *const c_void) -> alloc::vec::Vec<u8> {
    if passwd.is_null() {
        return raven_libc_compat::login_cap::LOGIN_DEFCLASS.to_vec();
    }
    // SAFETY: the caller's `struct passwd` has the shipped layout.
    let entry = unsafe { &*passwd.cast::<Passwd>() };
    if !entry.class.is_null() {
        // SAFETY: `pw_class` is a NUL-terminated string when non-null.
        let class = unsafe { crate::ffi::cstr::slice(entry.class) };
        if !class.is_empty() {
            return class.to_vec();
        }
    }
    if entry.uid == 0 {
        raven_libc_compat::login_cap::LOGIN_DEFROOTCLASS.to_vec()
    } else {
        raven_libc_compat::login_cap::LOGIN_DEFCLASS.to_vec()
    }
}

/// The setter for a null-class auth answer (the donor allows).
pub(crate) const ALLOW: c_int = 1;
