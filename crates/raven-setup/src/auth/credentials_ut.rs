// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{hash_password, verify_password};

#[test]
fn existing_raven_auth_password_interface_is_used() {
    let hash = hash_password("correct horse", b"test-salt").expect("hash");
    assert!(verify_password("correct horse", &hash));
    assert!(!verify_password("wrong", &hash));
}
