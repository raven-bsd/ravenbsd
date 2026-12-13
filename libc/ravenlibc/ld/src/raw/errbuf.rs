// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The 512-byte `dlerror` message and its provider pair.
//!
//! FreeBSD `rtld.c::dlerror` asks the thread library for the calling thread's message location
//! and the matching seen word; `rtld_lock.c::dlerror_dflt_init` installs a static fallback
//! before the thread library exists. This module keeps that split: [`ErrBuf`] owns the fallback
//! buffer and an optional provider pair, and every `dlerror` operation resolves the provider
//! first. The provider contract keeps the 512-byte bound and a NUL-terminated message.

use core::fmt;

/// The message capacity including the terminating NUL.
pub const MESSAGE_MAX: usize = 512;

/// The provider that returns the calling thread's message buffer.
pub type DlerrorLoc = unsafe extern "C" fn() -> *mut u8;
/// The provider that returns the calling thread's seen word (`0` pending, non-zero clear).
pub type DlerrorSeen = unsafe extern "C" fn() -> *mut i32;

/// A `dlerror` provider pair.
#[derive(Clone, Copy)]
pub struct ErrorProvider {
    /// The message location for the calling thread.
    pub loc: DlerrorLoc,
    /// The seen word for the calling thread.
    pub seen: DlerrorSeen,
}

/// A fixed error buffer with an optional per-thread provider.
pub struct ErrBuf {
    bytes: [u8; MESSAGE_MAX],
    len: usize,
    pending: bool,
    provider: Option<ErrorProvider>,
}

// The provider pair is the C ABI seam of `dlerror`; every unsafe block names the provider
// contract that makes it sound.
#[allow(unsafe_code)]
impl ErrBuf {
    /// An empty buffer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: [0; MESSAGE_MAX],
            len: 0,
            pending: false,
            provider: None,
        }
    }

    /// Install the calling thread's error provider.
    ///
    /// # Safety
    /// Each callback must return NULL or the current thread's live, aligned
    /// message/seen storage, initialized and writable for MESSAGE_MAX bytes / one i32.
    /// The message must contain a NUL within MESSAGE_MAX bytes.
    /// The two storage regions must not overlap. The pair must remain valid while installed.
    /// No other user of that storage may mutate it while a slice returned by this
    /// buffer is borrowed.
    ///
    /// ```compile_fail
    /// use raven_libc_rtld::errbuf::{ErrBuf, ErrorProvider};
    /// fn install(buffer: &mut ErrBuf, provider: ErrorProvider) {
    ///     buffer.install_provider(provider);
    /// }
    /// ```
    pub unsafe fn install_provider(&mut self, provider: ErrorProvider) {
        self.provider = Some(provider);
    }

    /// Clear the pending message.
    pub fn clear(&mut self) {
        if let Some((_, seen)) = self.provider_slot() {
            // SAFETY: the provider contract returns the calling thread's live seen word.
            unsafe { *seen = 1 };
        } else {
            self.pending = false;
        }
    }

    /// Format a message into the buffer.
    pub fn set(&mut self, args: fmt::Arguments<'_>) {
        if let Some((loc, seen)) = self.provider_slot() {
            // SAFETY: the provider contract returns a live, writable 512-byte message buffer
            // and the calling thread's seen word.
            let len = unsafe { write_message(loc, args) };
            // SAFETY: the same contract covers the seen word.
            unsafe { *seen = 0 };
            self.len = len;
        } else {
            // SAFETY: `self.bytes` is a live 512-byte array.
            self.len = unsafe { write_message(self.bytes.as_mut_ptr(), args) };
            self.pending = true;
        }
    }

    /// The current message, without consuming it.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        if let Some((loc, _)) = self.provider_slot() {
            let len = message_len(loc);
            // SAFETY: the provider contract keeps `loc` live and NUL-terminated for the
            // calling thread.
            return unsafe { core::slice::from_raw_parts(loc, len) };
        }
        self.bytes.get(..self.len).unwrap_or(&[])
    }

    /// Take the message once; a second call returns `None` until a new error is set.
    pub fn take_once(&mut self) -> Option<&[u8]> {
        if let Some((loc, seen)) = self.provider_slot() {
            // SAFETY: the provider contract returns the calling thread's live seen word.
            if unsafe { *seen } != 0 {
                return None;
            }
            // SAFETY: the same contract covers the seen word and the message buffer.
            unsafe { *seen = 1 };
            let len = message_len(loc);
            // SAFETY: the message stays live for the calling thread.
            return Some(unsafe { core::slice::from_raw_parts(loc, len) });
        }
        if self.pending {
            self.pending = false;
            Some(self.bytes.get(..self.len).unwrap_or(&[]))
        } else {
            None
        }
    }

    fn provider_slot(&self) -> Option<(*mut u8, *mut i32)> {
        let provider = self.provider?;
        // SAFETY: a provider is installed only by the loader startup path, and its contract
        // returns the calling thread's live message buffer and seen word.
        let loc = unsafe { (provider.loc)() };
        // SAFETY: see above.
        let seen = unsafe { (provider.seen)() };
        if loc.is_null() || seen.is_null() {
            None
        } else {
            Some((loc, seen))
        }
    }
}

impl Default for ErrBuf {
    fn default() -> Self {
        Self::new()
    }
}

/// Format `args` into a 512-byte message buffer; returns the message length.
///
/// # Safety
///
/// `buffer` must point at a writable `MESSAGE_MAX`-byte region.
#[allow(unsafe_code)]
unsafe fn write_message(buffer: *mut u8, args: fmt::Arguments<'_>) -> usize {
    // SAFETY: the caller guarantees a writable `MESSAGE_MAX`-byte region; the writer keeps
    // every access inside it.
    let bytes = unsafe { core::slice::from_raw_parts_mut(buffer, MESSAGE_MAX) };
    let mut writer = Writer { bytes, len: 0 };
    let _ = fmt::write(&mut writer, args);
    // Reserve the last byte for the NUL `dlerror` returns to C.
    let len = writer.len.min(MESSAGE_MAX.saturating_sub(1));
    // SAFETY: `len < MESSAGE_MAX`, so the slot is inside the region.
    unsafe { *buffer.add(len) = 0 };
    len
}

/// The bounded length of a NUL-terminated provider message.
#[allow(unsafe_code)]
fn message_len(buffer: *mut u8) -> usize {
    for index in 0..MESSAGE_MAX {
        // SAFETY: the provider contract keeps `buffer` live for `MESSAGE_MAX` bytes.
        if unsafe { *buffer.add(index) } == 0 {
            return index;
        }
    }
    MESSAGE_MAX
}

struct Writer<'a> {
    bytes: &'a mut [u8],
    len: usize,
}

impl fmt::Write for Writer<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let room = self.bytes.len().saturating_sub(self.len);
        let take = room.min(text.len());
        if let (Some(dst), Some(src)) = (
            self.bytes.get_mut(self.len..self.len.saturating_add(take)),
            text.as_bytes().get(..take),
        ) {
            dst.copy_from_slice(src);
        }
        self.len = self.len.saturating_add(take);
        Ok(())
    }
}

#[cfg(test)]
#[path = "../errbuf_ut.rs"]
mod tests;
