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
    let fd = mkstemp_impl(&mut template, flags(), &mut open, &mut random).unwrap();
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
    assert_eq!(
        mkstemp_impl(&mut template, flags(), &mut open, &mut random),
        Ok(3)
    );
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
    let fd = mkstemp_impl(&mut template, flags(), &mut open, &mut random).unwrap();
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
        mkstemp_impl(&mut template, flags(), &mut open, &mut random),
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
    assert_eq!(
        mkstemp_impl(&mut template, flags(), &mut open, &mut random),
        Ok(5)
    );
    assert_eq!(
        seen,
        alloc::vec![b"tmpAAAAAA".to_vec(), b"tmpBBBBBB".to_vec()]
    );
    assert_eq!(template, b"tmpBBBBBB");
}

#[test]
fn mkostemp_ors_the_caller_flags_and_keeps_mode_0600() {
    let extra = (O_CLOEXEC | O_APPEND) as u32;
    let mut template = b"tmpXXXXXX".to_vec();
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"AbC123");
    let mut seen = None;
    let mut open = |path: &[u8], open_flags: u32, mode: u32| {
        seen = Some((path.to_vec(), open_flags, mode));
        Ok(4)
    };
    let combined = open_flags(extra).unwrap();
    mkstemp_impl(&mut template, combined, &mut open, &mut random).unwrap();
    assert_eq!(seen, Some((b"tmpAbC123".to_vec(), flags() | extra, 0o600)));
}

#[test]
fn mkostemp_rejects_an_unknown_flag() {
    assert_eq!(open_flags(0x4000_0000), Err(PlatformErrno(EINVAL as u16)));
}

#[test]
fn mkostemp_literal_path_is_opened_with_the_caller_flags() {
    let extra = O_CLOEXEC as u32;
    let mut template = b"literal".to_vec();
    let mut random = |_out: &mut [u8; 6]| panic!("literal template must not randomize");
    let mut seen = None;
    let mut open = |path: &[u8], open_flags: u32, mode: u32| {
        seen = Some((path.to_vec(), open_flags, mode));
        Ok(8)
    };
    let combined = open_flags(extra).unwrap();
    assert_eq!(
        mkstemp_impl(&mut template, combined, &mut open, &mut random),
        Ok(8)
    );
    assert_eq!(seen, Some((b"literal".to_vec(), flags() | extra, 0o600)));
}

#[test]
fn mkostemp_collision_retries_and_keeps_the_caller_flags() {
    let extra = O_APPEND as u32;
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
    let mut open = |path: &[u8], open_flags: u32, mode: u32| {
        seen.push((path.to_vec(), open_flags, mode));
        if seen.len() == 1 {
            Err(PlatformErrno(EEXIST as u16))
        } else {
            Ok(5)
        }
    };
    let combined = open_flags(extra).unwrap();
    assert_eq!(
        mkstemp_impl(&mut template, combined, &mut open, &mut random),
        Ok(5)
    );
    assert_eq!(
        seen,
        alloc::vec![
            (b"tmpAAAAAA".to_vec(), flags() | extra, 0o600),
            (b"tmpBBBBBB".to_vec(), flags() | extra, 0o600)
        ]
    );
}
