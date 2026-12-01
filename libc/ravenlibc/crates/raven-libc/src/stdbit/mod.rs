// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! C entry points for the C23 `<stdbit.h>` families the package builds link.
//!
//! The family engine lives in `raven-libc-str`; these are the shell names for the widths
//! referenced by the current package set. The whole 14 x 5 family is declared by the header and
//! can be added here as later packages need it.

use core::ffi::{c_uint, c_ulong, c_ulonglong};

/// `stdc_leading_zeros_ul`.
///
/// # Safety
/// Pure function; no pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn stdc_leading_zeros_ul(x: c_ulong) -> c_uint {
    raven_libc_str::stdbit::stdc_leading_zeros_ul(x)
}

/// `stdc_leading_zeros_ull`.
///
/// # Safety
/// Pure function; no pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn stdc_leading_zeros_ull(x: c_ulonglong) -> c_uint {
    raven_libc_str::stdbit::stdc_leading_zeros_ull(x)
}

/// `stdc_trailing_zeros_ul`.
///
/// # Safety
/// Pure function; no pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn stdc_trailing_zeros_ul(x: c_ulong) -> c_uint {
    raven_libc_str::stdbit::stdc_trailing_zeros_ul(x)
}

/// `stdc_bit_width_ul`.
///
/// # Safety
/// Pure function; no pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn stdc_bit_width_ul(x: c_ulong) -> c_uint {
    raven_libc_str::stdbit::stdc_bit_width_ul(x)
}
