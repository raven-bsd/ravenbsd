// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::assertions_on_constants
)]

//! `secure_getenv`, the captured secure state and the start-stack decision.

use super::*;
use crate::env::table::EnvTable;

fn leak(bytes: &[u8]) -> &'static [u8] {
    Box::leak(bytes.to_vec().into_boxed_slice())
}

#[test]
fn getauxval_at_secure_reports_captured_state() {
    // The secure image: the spawner publishes AT_SECURE=1 and the start path captures it.
    capture_at_secure(secure_from_aux(
        Some(true),
        Some(0),
        Some(0),
        Some(0),
        Some(0),
    ));
    assert!(at_secure());
    // The ordinary image: AT_SECURE=0 is authoritative even though the identities are equal.
    capture_at_secure(secure_from_aux(
        Some(false),
        Some(0),
        Some(0),
        Some(0),
        Some(0),
    ));
    assert!(!at_secure());
    // The captured value is what getauxval(AT_SECURE) reports; the shell maps the record.
    capture_at_secure(true);
    assert_eq!(usize::from(at_secure()), 1);
    capture_at_secure(false);
    assert_eq!(usize::from(at_secure()), 0);
}

#[test]
fn published_at_secure_is_authoritative() {
    assert!(secure_from_aux(
        Some(true),
        Some(1000),
        Some(1000),
        Some(1000),
        Some(1000)
    ));
    assert!(!secure_from_aux(
        Some(false),
        Some(1000),
        Some(0),
        Some(1000),
        Some(0)
    ));
}

#[test]
fn missing_at_secure_falls_back_to_the_identities() {
    assert!(secure_from_aux(
        None,
        Some(1000),
        Some(0),
        Some(1000),
        Some(1000)
    ));
    assert!(secure_from_aux(
        None,
        Some(1000),
        Some(1000),
        Some(1000),
        Some(0)
    ));
    assert!(!secure_from_aux(
        None,
        Some(1000),
        Some(1000),
        Some(1000),
        Some(1000)
    ));
}

#[test]
fn missing_metadata_is_secure() {
    assert!(secure_from_aux(None, None, None, None, None));
    assert!(secure_from_aux(None, Some(1000), Some(1000), None, None));
}

#[test]
fn at_secure_hides_everything() {
    let mut env = EnvTable::new();
    env.adopt_initial(&[leak(b"PATH=/usr/bin\0")]);
    assert_eq!(
        secure_getenv(&env, b"PATH", false),
        Some(b"/usr/bin".as_slice())
    );
    assert_eq!(secure_getenv(&env, b"PATH", true), None);
}

#[test]
fn missing_and_invalid_names() {
    let env = EnvTable::new();
    assert_eq!(secure_getenv(&env, b"X", false), None);
    assert_eq!(secure_getenv(&env, b"A=B", false), None);
}
