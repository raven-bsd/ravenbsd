// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

extern crate std;

use super::{
    AllowedModule, ModuleMetadata, ModuleTrust, TrustError, TrustedKey, pack_signed_module,
};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::vec::Vec;

const BUILD: [u8; 32] = [0x27; 32];
const IMAGE: &[u8] = b"module bytes";

fn manifest(name: &[u8], dependencies: &[&[u8]]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RVNMOD1\0");
    bytes.extend_from_slice(&1u32.to_le_bytes()); // ABI version
    bytes.extend_from_slice(&9u32.to_le_bytes()); // signing key ID
    bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&(dependencies.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&BUILD);
    bytes.extend_from_slice(&Sha256::digest(IMAGE));
    bytes.extend_from_slice(name);
    for dependency in dependencies {
        bytes.push(dependency.len() as u8);
        bytes.extend_from_slice(dependency);
    }
    bytes
}

fn trusted_key(signer: &SigningKey) -> TrustedKey {
    TrustedKey {
        id: 9,
        public: signer.verifying_key().to_bytes(),
        revoked: false,
    }
}

fn allow() -> AllowedModule<'static> {
    AllowedModule {
        name: "dtrace",
        key: 9,
        abi: 1..=1,
        image_sha256: Sha256::digest(IMAGE).into(),
    }
}

#[test]
fn verifies_signed_allowlisted_bytes_and_returns_bound_metadata() {
    let signer = SigningKey::from_bytes(&[0x38; 32]);
    let bytes = manifest(b"dtrace", &[b"profile", b"sdt"]);
    let keys = [trusted_key(&signer)];
    let allowed = [allow()];
    let trust = ModuleTrust {
        keys: &keys,
        allowed: &allowed,
        abi: 1,
        build: BUILD,
    };
    let proof = trust
        .verify(&bytes, &signer.sign(&bytes).to_bytes(), IMAGE)
        .unwrap();
    assert_eq!(proof.name(), "dtrace");
    assert_eq!(proof.dependencies().collect::<Vec<_>>(), ["profile", "sdt"]);
    assert_eq!(proof.image(), IMAGE);
}

#[test]
fn rejects_unsigned_tampered_wrong_key_and_revoked_modules() {
    let signer = SigningKey::from_bytes(&[0x38; 32]);
    let other = SigningKey::from_bytes(&[0x48; 32]);
    let mut bytes = manifest(b"dtrace", &[]);
    let signature = signer.sign(&bytes).to_bytes();
    let keys = [trusted_key(&signer)];
    let allowed = [allow()];
    let mut trust = ModuleTrust {
        keys: &keys,
        allowed: &allowed,
        abi: 1,
        build: BUILD,
    };
    assert_eq!(
        trust.verify(&bytes, &[], IMAGE).err(),
        Some(TrustError::Unsigned)
    );
    assert_eq!(
        trust.verify(&bytes, &signature[..63], IMAGE).err(),
        Some(TrustError::Signature)
    );
    assert_eq!(
        trust.verify(&bytes, &signature, b"tampered").err(),
        Some(TrustError::ImageHash)
    );
    assert_eq!(
        trust
            .verify(&bytes, &other.sign(&bytes).to_bytes(), IMAGE)
            .err(),
        Some(TrustError::Signature)
    );
    bytes[84] = b'x';
    assert_eq!(
        trust.verify(&bytes, &signature, IMAGE).err(),
        Some(TrustError::Signature)
    );
    bytes[84] = b'd';
    let revoked = [TrustedKey {
        revoked: true,
        ..keys[0]
    }];
    trust.keys = &revoked;
    assert_eq!(
        trust.verify(&bytes, &signature, IMAGE).err(),
        Some(TrustError::KeyRevoked)
    );
    trust.keys = &[];
    assert_eq!(
        trust.verify(&bytes, &signature, IMAGE).err(),
        Some(TrustError::KeyUnknown)
    );
}

#[test]
fn rejects_malformed_and_policy_mismatched_metadata() {
    let signer = SigningKey::from_bytes(&[0x38; 32]);
    let keys = [trusted_key(&signer)];
    let allowed = [allow()];
    let trust = ModuleTrust {
        keys: &keys,
        allowed: &allowed,
        abi: 1,
        build: BUILD,
    };
    let verify = |bytes: &[u8]| {
        trust
            .verify(bytes, &signer.sign(bytes).to_bytes(), IMAGE)
            .err()
    };
    for malformed in [
        manifest(b"../dtrace", &[]),
        manifest(b"dtrace", &[b"sdt", b"profile"]),
        manifest(b"dtrace", &[b"dtrace"]),
        manifest(b"dtrace", &[b"sdt", b"sdt"]),
    ] {
        assert_eq!(verify(&malformed), Some(TrustError::Manifest));
    }
    let mut bytes = manifest(b"dtrace", &[]);
    assert_eq!(
        verify(&bytes[..bytes.len() - 1]),
        Some(TrustError::Manifest)
    );
    bytes.push(0);
    assert_eq!(verify(&bytes), Some(TrustError::Manifest));
    bytes.pop();
    bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
    assert_eq!(verify(&bytes), Some(TrustError::Abi));
    bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
    bytes[20] ^= 1;
    assert_eq!(verify(&bytes), Some(TrustError::Build));
    assert_eq!(
        verify(&manifest(b"other", &[])),
        Some(TrustError::NotAllowed)
    );
}

#[test]
fn manifest_builder_matches_the_signed_wire_format() {
    let mut metadata = ModuleMetadata {
        name: "dtrace",
        dependencies: &["profile", "sdt"],
        abi: 1,
        key: 9,
        build: BUILD,
    };
    assert_eq!(
        metadata.encode(IMAGE).unwrap(),
        manifest(b"dtrace", &[b"profile", b"sdt"])
    );
    metadata.dependencies = &["sdt", "profile"];
    assert_eq!(metadata.encode(IMAGE), Err(TrustError::Manifest));
    metadata.dependencies = &["sdt", "sdt"];
    assert_eq!(metadata.encode(IMAGE), Err(TrustError::Manifest));
    metadata.dependencies = &["dtrace"];
    assert_eq!(metadata.encode(IMAGE), Err(TrustError::Manifest));
    metadata.dependencies = &["p"; 33];
    assert_eq!(metadata.encode(IMAGE), Err(TrustError::Manifest));
    metadata.dependencies = &[];
    metadata.name = "DTrace";
    assert_eq!(metadata.encode(IMAGE), Err(TrustError::Manifest));
}

#[test]
fn packages_keep_the_manifest_signature_and_elf_together() {
    let signer = SigningKey::from_bytes(&[0x38; 32]);
    let keys = [trusted_key(&signer)];
    let allowed = [allow()];
    let trust = ModuleTrust {
        keys: &keys,
        allowed: &allowed,
        abi: 1,
        build: BUILD,
    };
    let bytes = manifest(b"dtrace", &[]);
    let signature = signer.sign(&bytes).to_bytes();
    let package = pack_signed_module(&bytes, &signature, IMAGE).unwrap();
    assert_eq!(&package[..8], b"RVNPKG1\0");
    assert_eq!(&package[8..12], &(bytes.len() as u32).to_le_bytes());
    assert_eq!(&package[12..12 + bytes.len()], bytes);
    assert_eq!(trust.verify_package(&package).unwrap().image(), IMAGE);

    for len in 0..package.len() {
        assert!(trust.verify_package(&package[..len]).is_err());
    }
    let mut extended = package.clone();
    extended.push(0);
    assert_eq!(
        trust.verify_package(&extended).err(),
        Some(TrustError::ImageHash)
    );
    let mut bad_length = package.clone();
    bad_length[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        trust.verify_package(&bad_length).err(),
        Some(TrustError::Package)
    );
}
