// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Sibling-module compile-fail checks for the retired completion issuance API.
//!
//! Each snippet compiles the production `protect_complete.rs` source directly. The removed
//! success-receipt and request-authority types must not be nameable by another module.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn source() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../kernel/src/memory/protect_complete.rs")
        .canonicalize()
        .expect("production protect_complete.rs")
}

fn compile(root: &Path, name: &str, body: &str) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    let production = source();
    let snippet = format!(
        "#![allow(dead_code)]\nextern crate self as raven_abi;\npub mod errno {{ pub struct Errno; impl Errno {{ pub const EAGAIN: Self = Self; }} }}\n#[path = {:?}]\nmod protect_complete;\n{body}\n",
        production.display().to_string()
    );
    fs::write(&source_path, snippet).expect("write snippet");
    Command::new("rustc")
        .arg("--edition=2024")
        .arg("--crate-type=lib")
        .arg("--emit=metadata")
        .arg("-o")
        .arg(&output_path)
        .arg(&source_path)
        .output()
        .expect("invoke rustc")
}

#[test]
fn completion_receipt_types_and_unconditional_issuance_are_not_nameable() {
    let root =
        std::env::temp_dir().join(format!("raven-kernel-compile-fail-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create compile-fail directory");

    let positive = compile(
        &root,
        "valid_policy_control",
        "pub fn ok() { let _ = protect_complete::TlbWait::new(0, 1, 2); let _ = protect_complete::unmap_disposition(true); }",
    );
    assert!(
        positive.status.success(),
        "production policy control failed to compile:\n{}",
        String::from_utf8_lossy(&positive.stderr)
    );

    for (name, body) in [
        (
            "literal_success_constructor",
            "pub fn bad() { let _ = protect_complete::TlbCompletion::from_flush; }",
        ),
        (
            "whole_root_success_constructor",
            "pub fn bad() { let _ = protect_complete::TlbCompletion::from_whole_root_retirement; }",
        ),
        (
            "pending_receipt_state",
            "pub fn bad() { let _ = protect_complete::RetirementState::new; }",
        ),
        (
            "caller_supplied_request",
            "pub fn bad() { let _ = protect_complete::RetirementRequest::new; }",
        ),
        (
            "caller_supplied_identity",
            "pub fn bad() { let _ = protect_complete::RootIdentity::new; }",
        ),
        (
            "caller_supplied_scope",
            "pub fn bad() { let _ = protect_complete::RetirementScope::whole_root; }",
        ),
    ] {
        let output = compile(&root, name, body);
        assert!(!output.status.success(), "{name} unexpectedly compiled");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("cannot find") || stderr.contains("no associated"),
            "{name} failed without an unresolved production type/constructor:\n{stderr}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}
