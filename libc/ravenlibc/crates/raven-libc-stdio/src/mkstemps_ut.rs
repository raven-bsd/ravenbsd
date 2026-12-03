// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Unit tests for [`crate::mkstemps`]: the donor `_gettemp` suffix rule, the `EINVAL`
//! cases and the `EEXIST` carry path.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use super::*;
use crate::fake_ut::leaked_state;
use raven_libc_abi::errno::Errno;

fn eexist() -> Fail {
    Fail::Errno(Errno(EEXIST as u16))
}

#[test]
fn mkstemps_replaces_the_x_run_and_keeps_the_suffix() {
    let state = leaked_state();
    let mut template = b"/tmp/ccacheXXXXXX.tmp".to_vec();
    let fd = mkstemps(state, &mut template, 4).expect("mkstemps");
    assert!(fd >= 3);
    assert_eq!(&template[template.len() - 4..], b".tmp");
    assert!(!template[..template.len() - 4].ends_with(b"X"));
    assert!(state.env().contents(&template).is_empty());
}

#[test]
fn mkstemps_carries_to_eexist_when_the_literal_name_exists() {
    let state = leaked_state();
    state.env().add_file(b"/tmp/literal.tmp", b"x", 1024);
    let mut template = b"/tmp/literal.tmp".to_vec();
    assert_eq!(mkstemps(state, &mut template, 4), Err(eexist()));
}

#[test]
fn mkstemps_rejects_an_all_suffix_template() {
    let state = leaked_state();
    let mut template = b"XXXX".to_vec();
    assert_eq!(
        mkstemps(state, &mut template, 4),
        Err(Fail::Errno(Errno(EINVAL as u16)))
    );
}

#[test]
fn mkstemps_rejects_a_slash_in_the_suffix() {
    let state = leaked_state();
    let mut template = b"/tmp/aXXXXXX.b/c".to_vec();
    assert_eq!(
        mkstemps(state, &mut template, 4),
        Err(Fail::Errno(Errno(EINVAL as u16)))
    );
}

#[test]
fn a_longer_run_draws_more_than_one_random_suffix_block() {
    let state = leaked_state();
    let mut template = b"/tmp/XXXXXXXXXXXX.tmp".to_vec();
    let fd = mkstemps(state, &mut template, 4).expect("mkstemps");
    assert!(fd >= 3);
    assert!(!template[..template.len() - 4].contains(&b'X'));
}
