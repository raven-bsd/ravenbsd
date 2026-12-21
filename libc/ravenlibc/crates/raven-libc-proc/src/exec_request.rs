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
/// `flags` bit 1: `image` carries a held native scheme-file handle, and `image_len` is zero.
pub(crate) const EXEC_FLAG_FILE: u64 = 0x2;
#[cfg(target_os = "none")]
const EXEC_FLAG_SCRIPT: u64 = 0x4;

fn put_word(request: &mut [u8], index: usize, value: u64) {
    let offset = index.saturating_mul(8);
    if let Some(slot) = request.get_mut(offset..offset.saturating_add(8)) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

fn encode(words: [u64; REQUEST_WORDS - 1], cwd: &[u8], file: Option<u32>) -> KernelRequest {
    let mut kernel = [0u8; REQUEST_WORDS_EXTENDED * 8];
    for (index, value) in words.iter().enumerate() {
        put_word(&mut kernel, index, *value);
    }
    let mut flags = 0u64;
    if let Some(handle) = file {
        put_word(&mut kernel, 0, u64::from(handle));
        put_word(&mut kernel, 1, 0);
        flags |= EXEC_FLAG_FILE;
    }
    if cwd.is_empty() {
        put_word(&mut kernel, 10, flags);
    } else {
        put_word(&mut kernel, 10, flags | EXEC_FLAG_CWD);
        put_word(&mut kernel, 11, cwd.as_ptr() as u64);
        put_word(&mut kernel, 12, cwd.len() as u64);
    }
    kernel
}

/// Pack the base request words and the optional cwd extension.
///
/// The cwd is userspace platform state; the replacement image needs it as `AT_RAVEN_CWD`. An
/// empty cwd keeps the base request only (`flags = 0`), so the kernel uses its default.
#[cfg(test)]
pub(crate) fn encode_request(words: [u64; REQUEST_WORDS - 1], cwd: &[u8]) -> KernelRequest {
    encode(words, cwd, None)
}

/// Pack a file-based `PROC_EXEC` request using a held native scheme-file handle.
///
/// The base 88-byte layout is unchanged: with `EXEC_FLAG_FILE`, word 0 is the handle value and
/// word 1 is zero, so an old image-pointer request cannot be confused with a file request.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) fn encode_file_request(
    file: u32,
    words: [u64; REQUEST_WORDS - 1],
    cwd: &[u8],
) -> KernelRequest {
    encode(words, cwd, Some(file))
}

/// Append the held script and the exact prefix libc used to select its interpreter.
#[cfg(target_os = "none")]
pub(crate) fn encode_script_request(
    base: KernelRequest,
    script: u32,
    prefix: &[u8],
) -> [u8; (REQUEST_WORDS_EXTENDED + 3) * 8] {
    let mut request = [0; (REQUEST_WORDS_EXTENDED + 3) * 8];
    request[..REQUEST_WORDS_EXTENDED * 8].copy_from_slice(&base);
    request[10 * 8] |= EXEC_FLAG_SCRIPT as u8;
    put_word(&mut request, REQUEST_WORDS_EXTENDED, u64::from(script));
    put_word(
        &mut request,
        REQUEST_WORDS_EXTENDED + 1,
        prefix.as_ptr() as u64,
    );
    put_word(
        &mut request,
        REQUEST_WORDS_EXTENDED + 2,
        prefix.len() as u64,
    );
    request
}

#[cfg(test)]
#[path = "exec_request_ut.rs"]
mod tests;
