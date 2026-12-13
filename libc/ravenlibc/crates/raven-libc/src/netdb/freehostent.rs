// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `freehostent(3)`: free a record returned by `getipnodebyname`.
// RavenBSD: transpiled from freebsd:lib/libc/net/name6.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
//!
//! Transpiled from FreeBSD `lib/libc/net/name6.c`
//! (`freebsd=133344405f532bd54ff3629a77d4c4e062f01fdb`): the record is one
//! allocation made by `getipnodebyname`'s `_hpcopy`, so `freehostent` is the
//! matching `free`.

use core::ffi::c_void;

use super::records::Hostent;

unsafe extern "C" {
    fn free(pointer: *mut c_void);
}

/// Free the record returned by `getipnodebyname`.
///
/// # Safety
/// `record` is NULL or a pointer returned by `getipnodebyname`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn freehostent(record: *mut Hostent) {
    if !record.is_null() {
        // SAFETY: the pointer came from the single allocation of `_hpcopy`.
        unsafe { free(record.cast()) };
    }
}
