// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Compile-fail boundary checks for the production frame construction/ownership surface.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn rlib() -> PathBuf {
    let exe = std::env::current_exe().expect("current test executable");
    let deps = exe.parent().expect("test binary directory");
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(deps)
        .expect("read target deps")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "rlib")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("libraven_frame_ownership-"))
        })
        .filter_map(|path| {
            let modified = fs::metadata(&path).ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    candidates.sort_by_key(|(modified, _)| *modified);
    candidates
        .pop()
        .map(|(_, path)| path)
        .expect("production frame-ownership rlib")
}

fn compile(root: &Path, name: &str, source: &str) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    fs::write(&source_path, source).expect("write compile-fail snippet");
    let rlib = rlib();
    let deps = rlib.parent().expect("rlib directory").to_path_buf();
    Command::new("rustc")
        .arg("--edition=2024")
        .arg("--crate-type=lib")
        .arg("--emit=metadata")
        .arg("-o")
        .arg(&output_path)
        .arg("-L")
        .arg(format!("dependency={}", deps.display()))
        .arg("--extern")
        .arg(format!("raven_frame_ownership={}", rlib.display()))
        .arg(&source_path)
        .output()
        .expect("invoke rustc")
}

#[test]
fn construction_tokens_and_existing_callbacks_cannot_be_forged_or_miscalled() {
    let root = std::env::temp_dir().join(format!(
        "raven-frame-ownership-compile-fail-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create compile-fail directory");

    let positive = compile(
        &root,
        "valid_facade_control",
        "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn ok(p: facade::KernelPhysAddr) { let _ = facade::free_unlinked_table_frame(p, facade::TableToken::default()); }",
    );
    assert!(
        positive.status.success(),
        "facade control failed to compile:\n{}",
        String::from_utf8_lossy(&positive.stderr)
    );

    for (name, source, expected) in [
        (
            "token_private_literal",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad(p: facade::KernelPhysAddr) { let _ = facade::TableToken { frame: p }; }",
            "private",
        ),
        (
            "token_not_copy",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade::TableToken; pub fn bad() { let token = TableToken::default(); let first = token; let second = token; let _ = (first, second); }",
            "use of moved value",
        ),
        (
            "token_not_clone",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade::TableToken; pub fn bad() { let token = TableToken::default(); let _ = token.clone(); }",
            "no method named `clone`",
        ),
        (
            "published_cannot_be_live_marked_by_address",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad(p: facade::KernelPhysAddr) { let _ = facade::mark_table_live(p); }",
            "arguments",
        ),
        (
            "published_cannot_be_unwind_by_address",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad(p: facade::KernelPhysAddr) { let _ = facade::free_unlinked_table_frame(p); }",
            "arguments",
        ),
        (
            "rollback_without_admission_token",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad(p: facade::KernelPhysAddr) { let _ = facade::rollback_admitted_frame(p); }",
            "arguments",
        ),
        (
            "admit_without_construction_token",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad(p: facade::KernelPhysAddr) { let _ = facade::admit_table_frame(p); }",
            "arguments",
        ),
        (
            "reattach_without_detach_token",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad(p: facade::KernelPhysAddr) { let _ = facade::mark_table_reattached(p); }",
            "arguments",
        ),
        (
            "bare_pa_detach_token",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad(p: facade::KernelPhysAddr) { let _ = facade::mark_table_detached(p); }",
            "arguments",
        ),
        (
            "bare_pa_removal_detach_token",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad(p: facade::KernelPhysAddr) { let _ = facade::mark_table_detached_for_removal(p); }",
            "arguments",
        ),
        (
            "retirement_detach_authority_private",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad() { let _ = facade::RetirementDetachAuthority { _private: core::marker::PhantomData }; }",
            "private",
        ),
        (
            "removal_detach_authority_private",
            "extern crate raven_frame_ownership; use raven_frame_ownership::facade; pub fn bad() { let _ = facade::RemovalDetachAuthority { _private: () }; }",
            "private",
        ),
    ] {
        let output = compile(&root, name, source);
        assert!(
            !output.status.success(),
            "{name} unexpectedly compiled:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected),
            "{name} failed without expected {expected:?}:\n{stderr}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}
