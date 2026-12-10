// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `tempnam` path construction and collision loop tests.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;

fn taken(prefix: &[u8]) -> impl FnMut(&[u8]) -> Result<bool, raven_libc_platform::Errno> + '_ {
    move |path: &[u8]| Ok(path.starts_with(prefix))
}

#[test]
fn compose_path_joins_with_one_separator() {
    let mut out = [0u8; 64];
    let length = compose_path(b"/tmp", b"tmp.", b"ABC123", &mut out).expect("fits");
    assert_eq!(&out[..length], b"/tmp/tmp.ABC123");
    let length = compose_path(b"/tmp/", b"tmp.", b"ABC123", &mut out).expect("fits");
    assert_eq!(&out[..length], b"/tmp/tmp.ABC123");
}

#[test]
fn compose_path_rejects_an_overlong_result() {
    let mut out = [0u8; 16];
    assert_eq!(
        compose_path(b"/very/long/path", b"tmp.", b"ABC123", &mut out),
        None
    );
}

#[test]
fn tempnam_impl_tries_the_next_directory_when_the_first_is_taken() {
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"ABC123");
    let mut exists = taken(b"/taken/");
    let path = tempnam_impl(&[b"/taken", b"/free"], b"tmp.", &mut exists, &mut random)
        .expect("a free path");
    assert_eq!(path, b"/free/tmp.ABC123");
}

#[test]
fn tempnam_impl_uses_the_first_free_candidate() {
    let mut count = 0u8;
    let mut random = |out: &mut [u8; 6]| {
        count = count.wrapping_add(1);
        out.copy_from_slice(b"AAAAA0");
        out[5] = b'0'.wrapping_add(count % 10);
    };
    let mut exists = |_: &[u8]| Ok(false);
    let path = tempnam_impl(&[b"/tmp"], b"", &mut exists, &mut random).expect("a free path");
    assert_eq!(path, b"/tmp/AAAAA1");
}
