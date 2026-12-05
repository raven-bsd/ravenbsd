// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `vsprintf(3)` (and the `sprintf` trampoline target).
use core::ffi::{c_char, c_int};

use raven_libc_fmt::{FmtErr, vformat};

use crate::ffi::unbounded_sink::UnboundedSink;
use crate::stdio::va::{List, reader};

/// Format into the caller's unbounded buffer.
///
/// # Safety
/// `buffer` has room for the complete result; `format` is NUL terminated; the trampoline
/// built `list`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsprintf(
    buffer: *mut c_char,
    format: *const c_char,
    list: *mut List,
) -> c_int {
    if buffer.is_null() {
        return crate::ffi::map_fmt::apply(FmtErr::Invalid);
    }
    // SAFETY: the caller's format contract.
    let format = unsafe { crate::ffi::cstr::slice(format) };
    // SAFETY: the trampoline built the list.
    let mut env = crate::va::CEnv::new(
        unsafe { reader(list) },
        crate::stdio::vprintf::errno_text,
        crate::stdio::vprintf::alloc,
    );
    let options = crate::stdio::vprintf::options();
    let mut sink = UnboundedSink::new(buffer.cast());
    let result = vformat(
        &mut sink,
        format,
        &mut env,
        &options,
        &crate::stdio::vprintf::FloatHook,
    );
    // SAFETY: the result fits the caller's buffer; the C contract reserves one byte for the
    // terminating NUL after the formatted characters.
    unsafe { core::ptr::write(buffer.cast::<u8>().add(sink.len()), 0) };
    match result {
        Ok(total) => total,
        Err(error) => crate::ffi::map_fmt::apply(error),
    }
}
