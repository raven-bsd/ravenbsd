// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Exercise the offline tool and read its package with the kernel's verifier.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ed25519_dalek::SigningKey;
use raven_module::{AllowedModule, ModuleTrust, TrustedKey};
use sha2::{Digest, Sha256};

const SEED: [u8; 32] = [0x73; 32]; // Test data, never a production signing key.
const IMAGE: &[u8] = b"module object fixture";
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let parent = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let directory = parent.join(format!(
            "modsign-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        Self(directory)
    }

    fn sign(&self, seed: &[u8]) -> std::process::Output {
        let key = self.0.join("seed");
        let image = self.0.join("dtrace.ko");
        fs::write(&key, seed).unwrap();
        fs::write(&image, IMAGE).unwrap();
        Command::new(env!("CARGO_BIN_EXE_raven-modsign"))
            .args(["dtrace", "1", &"ab".repeat(32), "17"])
            .arg(key)
            .arg(image)
            .arg(self.0.join("dtrace.rko"))
            .args(["profile", "sdt"])
            .output()
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for file in ["seed", "dtrace.ko", "dtrace.rko"] {
            let _ = fs::remove_file(self.0.join(file));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn offline_signer_produces_an_authentic_package_without_overwriting_it() {
    let scratch = Scratch::new();
    let output = scratch.sign(&SEED);
    assert!(output.status.success(), "{:?}", output);
    let package = fs::read(scratch.0.join("dtrace.rko")).unwrap();
    let keys = [TrustedKey {
        id: 17,
        public: SigningKey::from_bytes(&SEED).verifying_key().to_bytes(),
        revoked: false,
    }];
    let allowed = [AllowedModule {
        name: "dtrace",
        key: 17,
        abi: 1..=1,
        image_sha256: Sha256::digest(IMAGE).into(),
    }];
    let trust = ModuleTrust {
        keys: &keys,
        allowed: &allowed,
        abi: 1,
        build: [0xab; 32],
    };
    let verified = trust.verify_package(&package).unwrap();
    assert_eq!(verified.name(), "dtrace");
    assert_eq!(verified.image(), IMAGE);
    assert_eq!(
        verified.dependencies().collect::<Vec<_>>(),
        ["profile", "sdt"]
    );

    assert!(!scratch.sign(&[0x35; 32]).status.success());
    assert_eq!(fs::read(scratch.0.join("dtrace.rko")).unwrap(), package);
}

#[test]
fn offline_signer_does_not_publish_a_package_with_an_invalid_seed_file() {
    let scratch = Scratch::new();
    for seed in [&SEED[..31], &[0x21; 33][..]] {
        let output = scratch.sign(seed);
        assert!(!output.status.success());
        assert!(!scratch.0.join("dtrace.rko").exists());
    }
}
