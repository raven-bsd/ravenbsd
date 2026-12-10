// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `strcoll(3)`, `strxfrm(3)` and their `_l` forms.
//!
//! The selected `LC_COLLATE` table decides the order: `C`/`POSIX` stay unsigned byte order and
//! `en_US.UTF-8` uses its installed primary/secondary/tertiary table. `strxfrm` emits the same
//! three levels as a byte key, so `strcmp(strxfrm(a), strxfrm(b))` has the sign of `strcoll`.

use core::ffi::{c_char, c_int, c_void};

use raven_libc_locale::collate::Collation;

fn collation(locale: *mut c_void) -> Option<&'static Collation> {
    // SAFETY: forwarded `locale_t` contract; NULL and `LC_GLOBAL_LOCALE` mean current.
    unsafe { crate::locale::collation_for_object(locale) }
}

fn compare(a: &[u8], b: &[u8], table: Option<&'static Collation>) -> c_int {
    match table {
        Some(table) => table.compare(a, b),
        // SAFETY: both slices came from NUL-terminated C strings.
        None => unsafe { raven_libc_str::raw::strcmp(a.as_ptr().cast(), b.as_ptr().cast()) },
    }
}

fn transform(dst: *mut c_char, src: &[u8], n: usize, table: Option<&'static Collation>) -> usize {
    let Some(table) = table else {
        // SAFETY: the caller's `strlcpy` contract.
        return unsafe { raven_libc_str::raw::strlcpy(dst.cast(), src.as_ptr().cast(), n) };
    };
    let need = table.xfrm_len(src);
    if need < n && !dst.is_null() {
        // SAFETY: the caller provides `n` writable bytes and `need + 1 <= n`.
        let out = unsafe { core::slice::from_raw_parts_mut(dst.cast::<u8>(), n) };
        table.xfrm(out, src);
        if let Some(term) = out.get_mut(need) {
            *term = 0;
        }
    }
    need
}

/// `strcoll`: the selected collation.
///
/// # Safety
/// Both pointers are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcoll(a: *const c_char, b: *const c_char) -> c_int {
    // SAFETY: the caller's `strcmp` contract.
    let left = unsafe { crate::ffi::cstr::slice(a) };
    // SAFETY: as above.
    let right = unsafe { crate::ffi::cstr::slice(b) };
    compare(left, right, crate::locale::current_collation())
}

/// `strxfrm`: emit the selected collation key (or `strlcpy` in the C locale).
///
/// # Safety
/// `dst` is writable for `n` bytes (`n == 0` allows NULL); `src` is NUL-terminated; no overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strxfrm(dst: *mut c_char, src: *const c_char, n: usize) -> usize {
    // SAFETY: the caller's `strlen` contract.
    let source = unsafe { crate::ffi::cstr::slice(src) };
    transform(dst, source, n, crate::locale::current_collation())
}

/// `strcoll_l`: the collation of the explicit locale object.
///
/// # Safety
/// As `strcoll`; `locale` is NULL, `LC_GLOBAL_LOCALE` or a live locale object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcoll_l(
    a: *const c_char,
    b: *const c_char,
    locale: *mut c_void,
) -> c_int {
    // SAFETY: the caller's `strcmp` contract.
    let left = unsafe { crate::ffi::cstr::slice(a) };
    // SAFETY: as above.
    let right = unsafe { crate::ffi::cstr::slice(b) };
    compare(left, right, collation(locale))
}

/// `strxfrm_l`: the transform of the explicit locale object.
///
/// # Safety
/// As `strxfrm`; `locale` is NULL, `LC_GLOBAL_LOCALE` or a live locale object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strxfrm_l(
    dst: *mut c_char,
    src: *const c_char,
    n: usize,
    locale: *mut c_void,
) -> usize {
    // SAFETY: the caller's `strlen` contract.
    let source = unsafe { crate::ffi::cstr::slice(src) };
    transform(dst, source, n, collation(locale))
}
