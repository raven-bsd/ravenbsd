// SPDX-License-Identifier: ISC
// Copyright (c) 1996, 1998 by Internet Software Consortium.
// Copyright (c) 1995 by International Business Machines, Inc.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: transpiled from freebsd:lib/libc/net/base64.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
// (target is a Rust slice instead of raw pointer arithmetic)
//
// Permission to use, copy, modify, and distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND INTERNET SOFTWARE CONSORTIUM DISCLAIMS
// ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES
// OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL INTERNET SOFTWARE
// CONSORTIUM BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL
// DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR
// PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS
// ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS
// SOFTWARE.
//!
//! `b64_pton`: the RFC 1521 base64 decoder.
//!
//! Transpiled from `freebsd:lib/libc/net/base64.c` @
//! 133344405f532bd54ff3629a77d4c4e062f01fdb, the same donor as `b64_ntop`.
//! The ISC and IBM permission notices and the donor's exact buffer rules are
//! preserved: whitespace is skipped anywhere, a missing or misplaced pad is an
//! error, and the extra bits past the last full byte must be zero.

use core::ffi::{c_char, c_int};

/// Decode one base64 character.
fn value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// C `isspace` in the C locale.
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// Read the next byte, or the donor's NUL sentinel past the end.
fn next(src: &[u8], index: &mut usize) -> u8 {
    match src.get(*index) {
        Some(byte) => {
            *index += 1;
            *byte
        }
        None => 0,
    }
}

/// Decode `src` into `target` (`None` counts the output without writing).
fn decode(src: &[u8], mut target: Option<&mut [u8]>) -> Option<usize> {
    let mut state = 0u8;
    let mut tarindex = 0usize;
    let mut index = 0usize;
    let mut padded = false;

    while index < src.len() {
        let ch = src[index];
        index += 1;
        if is_space(ch) {
            continue;
        }
        if ch == b'=' {
            padded = true;
            break;
        }
        let digit = value(ch)?;
        match state {
            0 => {
                if let Some(buffer) = target.as_deref_mut() {
                    if tarindex >= buffer.len() {
                        return None;
                    }
                    buffer[tarindex] = digit << 2;
                }
                state = 1;
            }
            1 => {
                if let Some(buffer) = target.as_deref_mut() {
                    if tarindex >= buffer.len() {
                        return None;
                    }
                    buffer[tarindex] |= digit >> 4;
                    let nextbyte = (digit & 0x0f) << 4;
                    if tarindex + 1 < buffer.len() {
                        buffer[tarindex + 1] = nextbyte;
                    } else if nextbyte != 0 {
                        return None;
                    }
                }
                tarindex += 1;
                state = 2;
            }
            2 => {
                if let Some(buffer) = target.as_deref_mut() {
                    if tarindex >= buffer.len() {
                        return None;
                    }
                    buffer[tarindex] |= digit >> 2;
                    let nextbyte = (digit & 0x03) << 6;
                    if tarindex + 1 < buffer.len() {
                        buffer[tarindex + 1] = nextbyte;
                    } else if nextbyte != 0 {
                        return None;
                    }
                }
                tarindex += 1;
                state = 3;
            }
            _ => {
                if let Some(buffer) = target.as_deref_mut() {
                    if tarindex >= buffer.len() {
                        return None;
                    }
                    buffer[tarindex] |= digit;
                }
                tarindex += 1;
                state = 0;
            }
        }
    }

    if padded {
        let mut ch = next(src, &mut index);
        match state {
            0 | 1 => return None,
            2 => {
                while ch != 0 && is_space(ch) {
                    ch = next(src, &mut index);
                }
                if ch != b'=' {
                    return None;
                }
                ch = next(src, &mut index);
            }
            _ => {}
        }
        while ch != 0 {
            if !is_space(ch) {
                return None;
            }
            ch = next(src, &mut index);
        }
        if let Some(buffer) = target.as_deref() {
            if tarindex < buffer.len() && buffer[tarindex] != 0 {
                return None;
            }
        }
    } else if state != 0 {
        return None;
    }

    Some(tarindex)
}

/// `b64_pton`: decode a NUL-terminated base64 string.
///
/// Returns the decoded length, or -1 on invalid input or a short target.
///
/// # Safety
/// `src` is NUL-terminated; `target` is NULL or writable for `targsize` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn b64_pton(src: *const c_char, target: *mut u8, targsize: usize) -> c_int {
    if src.is_null() {
        return -1;
    }
    // SAFETY: the caller supplies a NUL-terminated string.
    let source = unsafe { crate::ffi::cstr::slice(src) };
    let result = if target.is_null() {
        decode(source, None)
    } else {
        // SAFETY: the caller grants `targsize` writable bytes.
        let buffer = unsafe { core::slice::from_raw_parts_mut(target, targsize) };
        decode(source, Some(buffer))
    };
    match result {
        Some(length) => c_int::try_from(length).unwrap_or(-1),
        None => -1,
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "b64_pton_ut.rs"]
mod tests;
