// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `asctime_r`: the fixed 26-byte text form in the caller's buffer.

use core::ffi::{c_char, c_longlong};
use core::ptr;

use raven_libc_abi::structs::Tm as AbiTm;

use super::{read_abi_tm, zone};

/// `asctime_r`: write the fixed 26-byte C89 form into `buf`.
///
/// # Safety
/// `tm` is NULL or readable; `buf` points to at least 26 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asctime_r(tm: *const AbiTm, buf: *mut c_char) -> *mut c_char {
    if tm.is_null() || buf.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the C contract says `tm` is readable.
    let value = read_abi_tm(unsafe { &*tm });
    // SAFETY: the caller provides the 26-byte C buffer.
    let out = unsafe { &mut *(buf as *mut [u8; 26]) };
    match unsafe { raven_libc_time::asctime::asctime_r(&value, out) } {
        Ok(()) => buf,
        Err(error) => {
            crate::ffi::errno::set(error);
            ptr::null_mut()
        }
    }
}

/// `ctime_r`: the fixed 26-byte local-time form in the caller's buffer.
///
/// # Safety
/// `timep` is NULL or readable; `buf` points to at least 26 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ctime_r(timep: *const c_longlong, buf: *mut c_char) -> *mut c_char {
    if timep.is_null() || buf.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the C contract says `timep` is readable.
    let seconds = unsafe { *timep };
    // SAFETY: the caller provides the 26-byte C buffer; `ctime_r` writes it or fails.
    let out = unsafe { &mut *(buf as *mut [u8; 26]) };
    let result =
        zone::with_cache(|cache| raven_libc_time::asctime::ctime_r(cache.state(), seconds, out));
    match result {
        Ok(()) => buf,
        Err(error) => {
            crate::ffi::errno::set(error);
            ptr::null_mut()
        }
    }
}
