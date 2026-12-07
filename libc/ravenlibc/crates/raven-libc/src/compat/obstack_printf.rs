// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `obstack_printf(3)` and `obstack_vprintf(3)`.
//!
//! GNU semantics: format the arguments and append the bytes to the current
//! obstack object; the caller still calls `obstack_finish`. The format engine
//! is the existing one behind `vsnprintf`/`vasprintf`, so no formatting
//! behaviour is duplicated and `%n` keeps its meaning. glibc `libio/obprintf.c`
//! (LGPL-2.1+) was read for the contract only; this is original Rust over the
//! existing engine and the BSD `obstack_grow` primitive.

use core::ffi::{c_char, c_int};

use crate::stdio::va::{List, reader};
use crate::stdio::vprintf::{FloatHook, alloc, errno_text, options};

use super::obstack::Obstack;

/// `obstack_vprintf`.
///
/// # Safety
/// `obstack` is a live initialised obstack; `format` is NUL terminated; `list`
/// is the `va_list` the trampoline built.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obstack_vprintf(
    obstack: *mut Obstack,
    format: *const c_char,
    list: *mut List,
) -> c_int {
    if obstack.is_null() || format.is_null() {
        return -1;
    }
    // SAFETY: the caller's format contract.
    let format = unsafe { crate::ffi::cstr::slice(format) };
    // SAFETY: the trampoline built the list.
    let mut env = crate::va::CEnv::new(unsafe { reader(list) }, errno_text, alloc);
    let opts = options();
    let bytes = match raven_libc_stdio::vasprintf_core(format, &mut env, &opts, &FloatHook) {
        Ok(bytes) => bytes,
        Err(error) => return crate::ffi::map_fmt::apply(error),
    };
    let length = bytes.len();
    if length > c_int::MAX as usize {
        return -1;
    }
    // SAFETY: the obstack is live and `bytes` has `length` readable bytes.
    unsafe { super::obstack::grow(obstack, bytes.as_ptr(), length) };
    length as c_int
}

crate::raven_variadic!(prefix: "", export: "obstack_printf", target: crate::compat::obstack_printf::obstack_vprintf, named: 2);
