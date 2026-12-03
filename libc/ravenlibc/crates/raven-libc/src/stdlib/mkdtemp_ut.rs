// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use raven_libc_abi::errno::EACCES;

use super::*;

#[test]
fn a_six_x_template_creates_the_randomized_directory() {
    let mut template = b"tmpXXXXXX".to_vec();
    let mut seen = None;
    let mut mkdir = |path: &[u8], mode: u32| {
        seen = Some((path.to_vec(), mode));
        Ok(())
    };
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"AbC123");
    assert_eq!(mkdtemp_impl(&mut template, &mut mkdir, &mut random), Ok(()));
    assert_eq!(seen, Some((b"tmpAbC123".to_vec(), 0o700)));
    assert_eq!(template, b"tmpAbC123");
}

#[test]
fn a_literal_template_is_created_without_randomizing() {
    let mut template = b"literal".to_vec();
    let mut seen = None;
    let mut mkdir = |path: &[u8], mode: u32| {
        seen = Some((path.to_vec(), mode));
        Ok(())
    };
    let mut random = |_out: &mut [u8; 6]| panic!("literal template must not randomize");
    assert_eq!(mkdtemp_impl(&mut template, &mut mkdir, &mut random), Ok(()));
    assert_eq!(seen, Some((b"literal".to_vec(), 0o700)));
    assert_eq!(template, b"literal");
}

#[test]
fn a_collision_retries_with_a_new_suffix() {
    let mut template = b"tmpXXXXXX".to_vec();
    let mut attempt = 0;
    let mut seen = alloc::vec::Vec::new();
    let mut random = |out: &mut [u8; 6]| {
        attempt += 1;
        if attempt == 1 {
            out.copy_from_slice(b"AAAAAA");
        } else {
            out.copy_from_slice(b"BBBBBB");
        }
    };
    let mut mkdir = |path: &[u8], mode: u32| {
        assert_eq!(mode, 0o700);
        seen.push(path.to_vec());
        if seen.len() == 1 {
            Err(PlatformErrno(EEXIST as u16))
        } else {
            Ok(())
        }
    };
    assert_eq!(mkdtemp_impl(&mut template, &mut mkdir, &mut random), Ok(()));
    assert_eq!(
        seen,
        alloc::vec![b"tmpAAAAAA".to_vec(), b"tmpBBBBBB".to_vec()]
    );
    assert_eq!(template, b"tmpBBBBBB");
}

#[test]
fn a_non_collision_error_is_returned_without_retry() {
    let mut template = b"tmpXXXXXX".to_vec();
    let mut calls = 0;
    let mut mkdir = |_path: &[u8], _mode: u32| {
        calls += 1;
        Err(PlatformErrno(EACCES as u16))
    };
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"AbC123");
    assert_eq!(
        mkdtemp_impl(&mut template, &mut mkdir, &mut random),
        Err(PlatformErrno(EACCES as u16))
    );
    assert_eq!(calls, 1);
}

#[test]
fn an_empty_template_is_einval() {
    let mut template = alloc::vec::Vec::new();
    let mut mkdir = |_path: &[u8], _mode: u32| panic!("empty template must not call mkdir");
    let mut random = |_out: &mut [u8; 6]| panic!("empty template must not randomize");
    assert_eq!(
        mkdtemp_impl(&mut template, &mut mkdir, &mut random),
        Err(PlatformErrno(EINVAL as u16))
    );
}

#[test]
fn an_exhausted_collision_space_is_eexist() {
    let mut template = b"tmpXXXXXX".to_vec();
    let mut calls = 0;
    let mut mkdir = |_path: &[u8], _mode: u32| {
        calls += 1;
        Err(PlatformErrno(EEXIST as u16))
    };
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"AAAAAA");
    assert_eq!(
        mkdtemp_impl(&mut template, &mut mkdir, &mut random),
        Err(PlatformErrno(EEXIST as u16))
    );
    assert_eq!(calls, MAX_TRIES);
}
