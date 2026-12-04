// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The flat `PROC_EXEC` request layout.
//!
//! The base request is 88 bytes (11 words). An optional two-word extension publishes the
//! caller's working directory when `EXEC_FLAG_CWD` is set in `flags`; the base layout is
//! unchanged so a client that does not know the extension stays compatible.

/// The base 88-byte flat request, in field order.
pub(crate) const REQUEST_WORDS: usize = 11;
/// With `EXEC_FLAG_CWD` set, the cwd pointer and length follow the base request.
pub(crate) const REQUEST_WORDS_EXTENDED: usize = REQUEST_WORDS + 2;
/// The bytes handed to `proc_exec`.
pub(crate) type KernelRequest = [u8; REQUEST_WORDS_EXTENDED * 8];
/// `flags` bit 0: the extension words carry the caller's working directory.
pub(crate) const EXEC_FLAG_CWD: u64 = 0x1;

fn put_word(request: &mut KernelRequest, index: usize, value: u64) {
    let offset = index.saturating_mul(8);
    if let Some(slot) = request.get_mut(offset..offset.saturating_add(8)) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

/// Pack the base request words and the optional cwd extension.
///
/// The cwd is userspace platform state; the replacement image needs it as `AT_RAVEN_CWD`. An
/// empty cwd keeps the base request only (`flags = 0`), so the kernel uses its default.
pub(crate) fn encode_request(words: [u64; REQUEST_WORDS - 1], cwd: &[u8]) -> KernelRequest {
    let mut kernel = [0u8; REQUEST_WORDS_EXTENDED * 8];
    for (index, value) in words.iter().enumerate() {
        put_word(&mut kernel, index, *value);
    }
    if cwd.is_empty() {
        put_word(&mut kernel, 10, 0);
    } else {
        put_word(&mut kernel, 10, EXEC_FLAG_CWD);
        put_word(&mut kernel, 11, cwd.as_ptr() as u64);
        put_word(&mut kernel, 12, cwd.len() as u64);
    }
    kernel
}

#[cfg(test)]
#[path = "exec_request_ut.rs"]
mod tests;
