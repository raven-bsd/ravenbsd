// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raw byte pass-through for the userspace `fb:console` provider.
//!
//! `fb:console` is a transport sink. The kernel `DEBUG_WRITE` path owns the actual terminal
//! emulation, colour, cursor and framebuffer rendering. The provider must therefore forward the
//! console byte stream unchanged, split only at the kernel transfer limit.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

/// Maximum bytes accepted by one kernel `DEBUG_WRITE` call.
pub const DEBUG_WRITE_CHUNK: usize = 4096;

/// Forward `bytes` unchanged in kernel-sized chunks.
///
/// Host callers provide the write operation; the target binary binds it to
/// `raven_rt::debug_write`. Chunking preserves byte order and does not split terminal semantics
/// at the provider: the kernel parser is stateful across arbitrary write boundaries.
///
/// # Errors
///
/// Returns the first error reported by `write`.
pub fn forward<E>(
    bytes: &[u8],
    mut write: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<(), E> {
    for chunk in bytes.chunks(DEBUG_WRITE_CHUNK) {
        write(chunk)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
