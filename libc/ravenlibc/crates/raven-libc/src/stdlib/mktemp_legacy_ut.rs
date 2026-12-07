// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `_mktemp` is the historical `mktemp` entry point (FreeBSD `mktemp.c`).

#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use super::*;
use core::ffi::c_char;

fn template(slot: &mut [c_char; 16], text: &[u8]) {
    for (index, byte) in text.iter().enumerate() {
        slot[index] = *byte as c_char;
    }
}

#[test]
fn the_legacy_name_replaces_the_six_x_tail() {
    let mut path = [0 as c_char; 16];
    template(&mut path, b"/tmp/rlXXXXXX\0");
    // SAFETY: the template is NUL terminated with the six X's `mktemp` requires.
    let result = unsafe { _mktemp(path.as_mut_ptr()) };
    assert_eq!(result, path.as_mut_ptr());
    for slot in 7..13 {
        assert_ne!(path[slot], b'X' as c_char);
    }
    assert_eq!(path[13], 0);
}
