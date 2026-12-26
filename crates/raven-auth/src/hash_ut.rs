// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn the_default_hash_verifies_the_release_password() {
    assert!(verify_password("raven", DEFAULT_ROOT_HASH));
    assert!(!verify_password("raven!", DEFAULT_ROOT_HASH));
}

#[test]
fn the_default_hash_is_a_sha512_crypt_record() {
    assert!(DEFAULT_ROOT_HASH.starts_with("$6$"));
    assert_eq!(default_root_hash(), DEFAULT_ROOT_HASH);
}

#[test]
fn hash_password_is_deterministic() {
    let first = hash_password("raven", DEFAULT_ROOT_SALT).expect("hash");
    let second = hash_password("raven", DEFAULT_ROOT_SALT).expect("hash");
    assert_eq!(first, second);
    assert_eq!(first, DEFAULT_ROOT_HASH);
    assert!(verify_password("raven", &first));
    assert!(!verify_password("Raven", &first));
}

#[test]
fn generated_hashes_use_a_canonical_crypt_salt_field() {
    const CANONICAL: &str = "$6$rounds=5000$G3aRZtaEHFI9mxqP$NWDGRfLCpNbICW5P.FtjRWkSeV2R0JxL7QOLj/As2KydiD3R3HfBVGeHPfXTfAgrbrIlubqza9MTtpRUfXjv8.";
    assert_eq!(DEFAULT_ROOT_HASH, CANONICAL);
    let fields: Vec<&str> = DEFAULT_ROOT_HASH.split('$').collect();
    assert_eq!(fields.get(2), Some(&"rounds=5000"));
    assert_eq!(fields.get(3).map(|salt| salt.len()), Some(16));
    assert!(hash_password("raven", b"123456789012").expect("hash").starts_with("$6$rounds=5000$"));
    assert!(hash_password("raven", b"1234567890123").is_err());
    assert!(hash_password("raven", b"").is_err());
}

#[test]
fn a_malformed_hash_is_rejected() {
    assert!(!verify_password("raven", ""));
    assert!(!verify_password("raven", "not-a-hash"));
    assert!(!verify_password("raven", "$6$broken"));
}
