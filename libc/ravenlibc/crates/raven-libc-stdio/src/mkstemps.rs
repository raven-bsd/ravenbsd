// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: `mkstemps` is transpiled from freebsd:lib/libc/stdio/mktemp.c
// @ 133344405f532bd54ff3629a77d4c4e062f01fdb (`_gettemp` with `slen`), BSD-3-Clause,
// Copyright (c) 1987, 1993 The Regents of the University of California.
//
//! `mkstemps`: create a unique temporary file, keeping a caller suffix.
//!
//! The donor's `_gettemp` randomises the trailing `X` run that sits immediately before
//! the suffix, opens the result with `O_RDWR|O_CREAT|O_EXCL` and mode `0600`, and on
//! `EEXIST` increments that run with a carry from the first position to the suffix.
//! `slen < 0`, a suffix containing `/`, or an all-suffix template is `EINVAL`.
#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use raven_libc_abi::errno::Errno;
use raven_libc_abi::generated::errno::{EEXIST, EINVAL, EIO};
use raven_libc_abi::generated::fcntl::{O_CREAT, O_EXCL, O_RDWR};

use crate::state::State;
use crate::traits::Env;
use crate::{Fail, R};

/// The donor `padchar` alphabet (`_gettemp`).
const PADCHAR: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Randomise the trailing `X` run before the suffix, then open the template exclusively.
///
/// # Errors
/// `EINVAL` for an invalid template, `EEXIST` when every name is taken, `EIO` when a
/// randomised byte is outside the donor alphabet, or the platform `open` error.
pub fn mkstemps<E: Env>(
    state: &'static State<E>,
    template: &mut [u8],
    suffix_len: usize,
) -> R<i32> {
    if suffix_len >= template.len() {
        return Err(Fail::Errno(Errno(EINVAL as u16)));
    }
    let suffix_start = template.len() - suffix_len;
    if template[suffix_start..].contains(&b'/') {
        return Err(Fail::Errno(Errno(EINVAL as u16)));
    }

    // Fill the trailing X run with the donor pad alphabet. `random_suffix` provides six
    // characters per call; longer runs draw another six.
    let mut cursor = suffix_start;
    let mut random = [0u8; 6];
    let mut available = 0usize;
    while cursor > 0 && template[cursor - 1] == b'X' {
        if available == 0 {
            state.env().random_suffix(&mut random);
            available = random.len();
        }
        available = available.saturating_sub(1);
        let index = usize::from(random[available]) % PADCHAR.len();
        template[cursor - 1] = PADCHAR[index];
        cursor -= 1;
    }
    let start = cursor;
    let saved = template[start..suffix_start].to_vec();

    loop {
        match state.env().open(template, O_RDWR | O_CREAT | O_EXCL, 0o600) {
            Ok(fd) => return Ok(fd),
            Err(error) if error.0 == EEXIST as u16 => {}
            Err(error) => return Err(Fail::Errno(error)),
        }
        // The donor carry: increment the run; a character that wraps to the saved value
        // carries into the next position, and a carry past the suffix means EEXIST.
        let mut position = start;
        let mut carry = 0usize;
        loop {
            if position == suffix_start {
                return Err(Fail::Errno(Errno(EEXIST as u16)));
            }
            let Some(current) = PADCHAR.iter().position(|byte| *byte == template[position]) else {
                return Err(Fail::Errno(Errno(EIO as u16)));
            };
            let next = PADCHAR[(current + 1) % PADCHAR.len()];
            template[position] = next;
            if next == saved[carry] {
                position += 1;
                carry += 1;
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
#[path = "mkstemps_ut.rs"]
mod tests;
