// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The unbounded formatting sink used by `sprintf`/`vsprintf`.
//!
//! The C interface has no buffer length: the caller promises room for the complete result.
//! A bounded sink is therefore wrong here; it would either truncate the result or reject the
//! call. The sink writes successive conversions at increasing offsets and never reads back.

use raven_libc_fmt::traits::{Sink, SinkError};

/// A [`Sink`] over a caller-owned buffer without a bound.
pub(crate) struct UnboundedSink {
    base: *mut u8,
    len: usize,
}

impl UnboundedSink {
    /// Start at the caller's buffer.
    pub(crate) const fn new(base: *mut u8) -> Self {
        Self { base, len: 0 }
    }

    /// The number of bytes stored so far; the terminating NUL goes at this offset.
    pub(crate) const fn len(&self) -> usize {
        self.len
    }
}

impl Sink<u8> for UnboundedSink {
    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        if !bytes.is_empty() {
            // SAFETY: the caller's `sprintf` buffer has room for the complete result and
            // `len` is the number of bytes already stored.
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

#[cfg(test)]
#[path = "unbounded_sink_ut.rs"]
mod tests;
