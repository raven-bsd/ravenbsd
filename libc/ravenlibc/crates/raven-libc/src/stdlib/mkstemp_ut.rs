// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

fn flags() -> u32 {
    (O_RDWR | O_CREAT | O_EXCL) as u32
}

#[test]
fn literal_template_opens_without_random_suffix() {
    let mut template = b"dup".to_vec();
    let mut seen = None;
    let mut open = |path: &[u8], open_flags: u32, mode: u32| {
        seen = Some((path.to_vec(), open_flags, mode));
        Ok(7)
    };
    let mut random = |_out: &mut [u8; 6]| panic!("literal template must not randomize");
    let fd = mkstemp_impl(&mut template, &mut open, &mut random).unwrap();
    assert_eq!(fd, 7);
    assert_eq!(seen, Some((b"dup".to_vec(), flags(), 0o600)));
    assert_eq!(template, b"dup");
}

#[test]
fn short_literal_template_is_not_rejected() {
    let mut template = b"a".to_vec();
    let mut open = |path: &[u8], open_flags: u32, mode: u32| {
        assert_eq!(path, b"a");
        assert_eq!(open_flags, flags());
        assert_eq!(mode, 0o600);
        Ok(3)
    };
    let mut random = |_out: &mut [u8; 6]| panic!("literal template must not randomize");
    assert_eq!(mkstemp_impl(&mut template, &mut open, &mut random), Ok(3));
    assert_eq!(template, b"a");
}

#[test]
fn trailing_x_template_randomizes_and_opens() {
    let mut template = b"tmpXXXXXX".to_vec();
    let mut seen = Vec::new();
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"AbC123");
    let mut open = |path: &[u8], open_flags: u32, mode: u32| {
        seen.push((path.to_vec(), open_flags, mode));
        Ok(9)
    };
    let fd = mkstemp_impl(&mut template, &mut open, &mut random).unwrap();
    assert_eq!(fd, 9);
    assert_eq!(seen, alloc::vec![(b"tmpAbC123".to_vec(), flags(), 0o600)]);
    assert_eq!(template, b"tmpAbC123");
}

#[test]
fn literal_collision_returns_eexist_without_retry() {
    let mut template = b"dup".to_vec();
    let mut calls = 0;
    let mut open = |_path: &[u8], _flags: u32, _mode: u32| {
        calls += 1;
        Err(PlatformErrno(EEXIST as u16))
    };
    let mut random = |_out: &mut [u8; 6]| panic!("literal template must not randomize");
    assert_eq!(
        mkstemp_impl(&mut template, &mut open, &mut random),
        Err(PlatformErrno(EEXIST as u16))
    );
    assert_eq!(calls, 1);
    assert_eq!(template, b"dup");
}

#[test]
fn trailing_x_collision_retries_with_a_new_suffix() {
    let mut template = b"tmpXXXXXX".to_vec();
    let mut attempt = 0;
    let mut seen = Vec::new();
    let mut random = |out: &mut [u8; 6]| {
        attempt += 1;
        if attempt == 1 {
            out.copy_from_slice(b"AAAAAA");
        } else {
            out.copy_from_slice(b"BBBBBB");
        }
    };
    let mut open = |path: &[u8], _flags: u32, _mode: u32| {
        seen.push(path.to_vec());
        if seen.len() == 1 {
            Err(PlatformErrno(EEXIST as u16))
        } else {
            Ok(5)
        }
    };
    assert_eq!(mkstemp_impl(&mut template, &mut open, &mut random), Ok(5));
    assert_eq!(
        seen,
        alloc::vec![b"tmpAAAAAA".to_vec(), b"tmpBBBBBB".to_vec()]
    );
    assert_eq!(template, b"tmpBBBBBB");
}
