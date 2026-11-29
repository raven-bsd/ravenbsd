// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

fn free_after_first_suffix() -> impl FnMut(&[u8]) -> Result<bool, PlatformErrno> {
    let mut calls = 0usize;
    move |_path: &[u8]| {
        calls += 1;
        Ok(calls == 1)
    }
}

#[test]
fn a_six_x_template_becomes_a_free_name() {
    let mut template = b"tmpXXXXXX".to_vec();
    let mut exists = free_after_first_suffix();
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"AbC123");
    assert_eq!(mktemp_impl(&mut template, &mut exists, &mut random), Ok(()));
    assert_eq!(template, b"tmpAbC124");
}

#[test]
fn a_template_without_the_six_x_tail_is_einval() {
    let mut template = b"tmpXXXXX".to_vec();
    let mut exists = |_path: &[u8]| Ok(false);
    let mut random = |_out: &mut [u8; 6]| panic!("invalid template must not randomize");
    assert_eq!(
        mktemp_impl(&mut template, &mut exists, &mut random),
        Err(PlatformErrno(EINVAL as u16))
    );
}

#[test]
fn a_short_template_is_einval() {
    let mut template = b"XX".to_vec();
    let mut exists = |_path: &[u8]| Ok(false);
    let mut random = |_out: &mut [u8; 6]| panic!("invalid template must not randomize");
    assert_eq!(
        mktemp_impl(&mut template, &mut exists, &mut random),
        Err(PlatformErrno(EINVAL as u16))
    );
}

#[test]
fn a_read_only_directory_still_returns_a_name_and_creates_no_file() {
    // `exists` is the only filesystem call; a free name returns the mutated template and the
    // function never opens it.
    let mut template = b"/read-only/tmpXXXXXX".to_vec();
    let mut exists = |_path: &[u8]| Ok(false);
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"000000");
    assert_eq!(mktemp_impl(&mut template, &mut exists, &mut random), Ok(()));
    assert_eq!(template, b"/read-only/tmp000000");
}

#[test]
fn a_full_suffix_space_is_eexist() {
    let mut template = b"tmpXXXXXX".to_vec();
    let mut exists = |_path: &[u8]| Ok(true);
    // Start at the last candidate; the very next bump wraps and reports exhaustion.
    let mut random = |out: &mut [u8; 6]| out.copy_from_slice(b"zzzzzz");
    assert_eq!(
        mktemp_impl(&mut template, &mut exists, &mut random),
        Err(PlatformErrno(EEXIST as u16))
    );
}
