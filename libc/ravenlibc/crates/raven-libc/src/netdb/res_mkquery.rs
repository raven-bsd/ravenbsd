// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `res_mkquery(3)` over the resolver's tested query builder.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::Errno;
use raven_libc_net::ErrnoExt;
use raven_libc_resolv::NO_RECOVERY;

/// `res_mkquery(3)`.
///
/// # Safety
/// `dname` is a NUL-terminated string and `buf` is writable for `buflen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_mkquery(
    op: c_int,
    dname: *const c_char,
    class: c_int,
    rtype: c_int,
    _data: *const u8,
    _datalen: c_int,
    _newrr: *const u8,
    buf: *mut u8,
    buflen: c_int,
) -> c_int {
    if dname.is_null() || buf.is_null() || buflen <= 0 {
        crate::ffi::errno::set(Errno::EINVAL);
        // SAFETY: the process h_errno cell is the same one __h_errno_location exposes.
        unsafe { crate::netdb::h_errno::h_errno = NO_RECOVERY };
        return -1;
    }
    let (Ok(op), Ok(class), Ok(rtype), Ok(buflen)) = (
        u8::try_from(op),
        u16::try_from(class),
        u16::try_from(rtype),
        usize::try_from(buflen),
    ) else {
        crate::ffi::errno::set(Errno::EINVAL);
        // SAFETY: as above.
        unsafe { crate::netdb::h_errno::h_errno = NO_RECOVERY };
        return -1;
    };
    // SAFETY: the caller's string and writable buffer contracts.
    let name = unsafe { crate::ffi::cstr::slice(dname) };
    // SAFETY: the caller granted `buflen` writable bytes.
    let buf = unsafe { core::slice::from_raw_parts_mut(buf, buflen) };
    match crate::netdb::records::resolver_mkquery(op, name, class, rtype, buf) {
        Some(length) => c_int::try_from(length).unwrap_or(c_int::MAX),
        None => {
            crate::ffi::errno::set(Errno::EINVAL);
            // SAFETY: as above.
            unsafe { crate::netdb::h_errno::h_errno = NO_RECOVERY };
            -1
        }
    }
}

#[cfg(test)]
#[path = "res_mkquery_ut.rs"]
mod tests;
