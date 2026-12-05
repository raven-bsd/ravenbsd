// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `vsprintf(3)` (and the `sprintf` trampoline target).
use core::ffi::{c_char, c_int};

use raven_libc_fmt::traits::{Sink, SinkError};
use raven_libc_fmt::{FmtErr, vformat};

use crate::stdio::va::{List, reader};

/// Writes the formatted bytes into the caller's buffer without a bound.
///
/// `sprintf` has no buffer length in its C interface: the caller promises room for the
/// complete result. A bounded sink is therefore wrong here; it would either truncate the
/// result or reject the call with `EOVERFLOW` (the previous `usize::MAX` delegation did the
/// latter, so every `sprintf` returned -1 and advanced the caller's pointer backwards).
struct UnboundedSink {
    base: *mut u8,
    len: usize,
}

impl Sink<u8> for UnboundedSink {
    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        if !bytes.is_empty() {
            // SAFETY: the `sprintf` contract gives the caller's buffer enough room for the
            // complete result, and `len` is the number of bytes already stored.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.base.add(self.len), bytes.len())
            };
            self.len = self.len.wrapping_add(bytes.len());
        }
        Ok(())
    }

    fn pad(&mut self, byte: u8, count: usize) -> Result<(), SinkError> {
        if count != 0 {
            // SAFETY: as `write`; `pad` stores the same number of bytes the conversion needs.
            unsafe { core::ptr::write_bytes(self.base.add(self.len), byte, count) };
            self.len = self.len.wrapping_add(count);
        }
        Ok(())
    }
}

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
    let mut sink = UnboundedSink {
        base: buffer.cast(),
        len: 0,
    };
    let result = vformat(
        &mut sink,
        format,
        &mut env,
        &options,
        &crate::stdio::vprintf::FloatHook,
    );
    // SAFETY: the result fits the caller's buffer; the C contract reserves one byte for the
    // terminating NUL after the formatted characters.
    unsafe { core::ptr::write(sink.base.add(sink.len), 0) };
    match result {
        Ok(total) => total,
        Err(error) => crate::ffi::map_fmt::apply(error),
    }
}
