// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `b64_ntop`: the RFC 1521 base64 encoder.
//!
//! Transpiled from `freebsd:lib/libc/net/base64.c` @
//! 133344405f532bd54ff3629a77d4c4e062f01fdb. The donor file carries the
//! Internet Software Consortium and IBM permission notices; the algorithm and
//! the two error conditions are kept: -1 when the target cannot hold four
//! output characters plus the terminating NUL.

use core::ffi::{c_char, c_int};

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const PAD64: u8 = b'=';

fn emit(target: *mut c_char, datalength: &mut usize, targsize: usize, byte: u8) -> bool {
    if *datalength >= targsize {
        return false;
    }
    // SAFETY: the caller supplied `targsize` writable bytes; datalength is below it.
    unsafe { *target.add(*datalength) = byte as c_char };
    *datalength += 1;
    true
}

/// Encode `srclength` bytes at `src` into the NUL-terminated `target`.
///
/// Returns the encoded length, or -1 when `targsize` cannot hold the output.
///
/// # Safety
/// `src` is readable for `srclength` bytes and `target` is writable for
/// `targsize` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn b64_ntop(
    src: *const u8,
    srclength: usize,
    target: *mut c_char,
    targsize: usize,
) -> c_int {
    if src.is_null() || target.is_null() {
        return -1;
    }

    let mut datalength = 0usize;
    let mut remaining = srclength;
    let mut input_ptr = src;

    while remaining > 2 {
        // SAFETY: three readable bytes remain by the loop condition.
        let (i0, i1, i2) = unsafe { (*input_ptr, *input_ptr.add(1), *input_ptr.add(2)) };
        input_ptr = unsafe { input_ptr.add(3) };
        remaining -= 3;

        let output = [
            i0 >> 2,
            ((i0 & 0x03) << 4) + (i1 >> 4),
            ((i1 & 0x0f) << 2) + (i2 >> 6),
            i2 & 0x3f,
        ];
        if datalength + 4 > targsize {
            return -1;
        }
        for value in output {
            if !emit(target, &mut datalength, targsize, BASE64[value as usize]) {
                return -1;
            }
        }
    }

    if remaining != 0 {
        let mut input = [0u8; 3];
        for (index, slot) in input.iter_mut().enumerate().take(remaining) {
            // SAFETY: `remaining` readable bytes follow input_ptr.
            *slot = unsafe { *input_ptr.add(index) };
        }
        let output = [
            input[0] >> 2,
            ((input[0] & 0x03) << 4) + (input[1] >> 4),
            ((input[1] & 0x0f) << 2) + (input[2] >> 6),
        ];
        if datalength + 4 > targsize {
            return -1;
        }
        if !emit(
            target,
            &mut datalength,
            targsize,
            BASE64[output[0] as usize],
        ) {
            return -1;
        }
        if !emit(
            target,
            &mut datalength,
            targsize,
            BASE64[output[1] as usize],
        ) {
            return -1;
        }
        let third = if remaining == 1 {
            PAD64
        } else {
            BASE64[output[2] as usize]
        };
        if !emit(target, &mut datalength, targsize, third)
            || !emit(target, &mut datalength, targsize, PAD64)
        {
            return -1;
        }
    }

    if datalength >= targsize {
        return -1;
    }
    // SAFETY: the bound above leaves room for the terminating NUL.
    unsafe { *target.add(datalength) = 0 };
    c_int::try_from(datalength).unwrap_or(-1)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "b64_ntop_ut.rs"]
mod tests;
