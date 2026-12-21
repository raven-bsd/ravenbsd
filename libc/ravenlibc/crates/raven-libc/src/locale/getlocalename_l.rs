// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `getlocalename_l`: the glibc/FreeBSD query for one category's locale name.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use raven_libc_abi::errno::Errno;
use raven_libc_abi::misc::LC_ALL;
use raven_libc_locale::locale::Locale;

use super::{GLOBAL_SENTINEL, current_locale, current_table};

/// `getlocalename_l`: the interned name of `cat` in `locale`.
///
/// # Safety
/// `locale` is NULL, `LC_GLOBAL_LOCALE` or a locale object from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getlocalename_l(cat: c_int, locale: *mut c_void) -> *const c_char {
    let Some(category) = usize::try_from(cat)
        .ok()
        .filter(|value| *value < LC_ALL as usize)
    else {
        crate::ffi::errno::set(Errno::from_generated(raven_libc_abi::errno::EINVAL));
        return ptr::null();
    };
    let value = if locale.is_null() || locale as usize == GLOBAL_SENTINEL {
        current_locale()
    } else {
        // SAFETY: non-sentinel objects are Box<Locale> from `newlocale`/`duplocale`.
        unsafe { *(locale.cast::<Locale>()) }
    };
    value.cat.get(category).map_or(ptr::null(), |&name| {
        current_table().name(name).as_ptr().cast()
    })
}
