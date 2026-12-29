// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Compile-fail checks for the static removal-authority surface.
//!
//! The snippets are compiled by the same toolchain against the production `raven_rmm` rlib
//! produced by this test run. They prove that removed constructors/accessors and private
//! binding fields cannot be reached by a sibling crate, while the valid production API still
//! compiles.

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
            path.extension().is_some_and(|ext| ext == "rlib")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("libraven_rmm-"))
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
        .expect("production raven_rmm rlib")
}

fn compile(root: &Path, name: &str, source: &str) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    fs::write(&source_path, source).expect("write compile-fail snippet");
    let deps = rlib().parent().expect("rlib directory").to_path_buf();
    Command::new("rustc")
        .arg("--edition=2024")
        .arg("--crate-type=lib")
        .arg("--emit=metadata")
        .arg("--crate-name")
        .arg(name)
        .arg("-o")
        .arg(&output_path)
        .arg("-L")
        .arg(format!("dependency={}", deps.display()))
        .arg("--extern")
        .arg(format!("raven_rmm={}", rlib().display()))
        .arg(&source_path)
        .output()
        .expect("invoke rustc")
}

#[test]
fn removed_constructors_accessors_and_private_bindings_fail_to_compile() {
    let root = std::env::temp_dir().join(format!("raven-rmm-compile-fail-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create compile-fail directory");
    let cases = [
        (
            "removed_new",
            "extern crate raven_rmm; use raven_rmm::DetachedTables; pub fn bad() { let _ = DetachedTables::new(); }",
            "no associated function",
        ),
        (
            "removed_as_slice",
            "extern crate raven_rmm; use raven_rmm::DetachedTables; pub fn bad() { let d = DetachedTables::empty(); let _ = d.as_slice(); }",
            "no method named `as_slice`",
        ),
        (
            "removed_get",
            "extern crate raven_rmm; use raven_rmm::DetachedTables; pub fn bad() { let d = DetachedTables::empty(); let _ = d.get(0); }",
            "no method named `get`",
        ),
        (
            "private_relabel_identity",
            "extern crate raven_rmm; use raven_rmm::{DetachedTables, PhysAddr}; pub fn bad() { let mut d = DetachedTables::begin_removal(PhysAddr(4096), 1, 0x400000, 4096).unwrap(); d.identity = 2; }",
            "private",
        ),
        (
            "private_relabel_root",
            "extern crate raven_rmm; use raven_rmm::{DetachedTables, PhysAddr}; pub fn bad() { let mut d = DetachedTables::begin_removal(PhysAddr(4096), 1, 0x400000, 4096).unwrap(); d.root = PhysAddr(8192); }",
            "private",
        ),
        (
            "private_relabel_scope",
            "extern crate raven_rmm; use raven_rmm::{DetachedTables, PhysAddr}; pub fn bad() { let mut d = DetachedTables::begin_removal(PhysAddr(4096), 1, 0x400000, 4096).unwrap(); d.scope_len = 8192; }",
            "private",
        ),
        (
            "private_literal_construction",
            "extern crate raven_rmm; use raven_rmm::{DetachedTables, PhysAddr}; pub fn bad() { let _ = DetachedTables { frames: [PhysAddr(0); 16], len: 0, root: PhysAddr(4096), identity: 1, scope_start: 0x400000, scope_len: 4096, removed_start: None, removed_end: 0x401000, bound: true, sealed: false, failed: false }; }",
            "private",
        ),
        (
            "clone_not_available",
            "extern crate raven_rmm; use raven_rmm::DetachedTables; pub fn bad() { let d = DetachedTables::empty(); let _ = d.clone(); }",
            "no method named `clone`",
        ),
        (
            "consume_once_only",
            "extern crate raven_rmm; use raven_rmm::DetachedTables; pub fn bad() { let d = DetachedTables::empty(); let _ = d.consume(|_| ()); let _ = d.consume(|_| ()); }",
            "use of moved value",
        ),
        (
            "consume_slice_cannot_escape",
            "extern crate raven_rmm; use raven_rmm::{DetachedTables, PhysAddr}; pub fn bad() -> &'static [PhysAddr] { let mut d = DetachedTables::begin_removal(PhysAddr(4096), 1, 0x400000, 4096).unwrap(); assert!(d.seal()); d.consume(|frames| frames).unwrap() }",
            "lifetime may not live long enough",
        ),
        (
            "consume_slice_lifetime_escape",
            "extern crate raven_rmm; use raven_rmm::{DetachedTables, PhysAddr}; pub fn bad() { let mut d = DetachedTables::begin_removal(PhysAddr(4096), 1, 0x400000, 4096).unwrap(); assert!(d.seal()); let escaped = d.consume(|frames| frames); let _ = escaped.map(|frames| frames[0]); }",
            "lifetime",
        ),
        (
            "begin_removal_is_not_constructible_without_physaddr",
            "extern crate raven_rmm; use raven_rmm::DetachedTables; pub fn bad() { let _ = DetachedTables::begin_removal(0, 1, 0x400000, 4096); }",
            "expected `PhysAddr`",
        ),
    ];
    for (name, source, expected) in cases {
        let output = compile(&root, name, source);
        assert!(!output.status.success(), "{name} unexpectedly compiled");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected),
            "{name} failed without expected {expected:?}:\n{stderr}"
        );
        assert!(
            stderr.contains("error"),
            "{name} failed without a compiler error:\n{stderr}"
        );
    }

    let valid = compile(
        &root,
        "valid_authority_api",
        "extern crate raven_rmm; use raven_rmm::{DetachedTables, PhysAddr}; pub fn ok() { let mut d = DetachedTables::begin_removal(PhysAddr(4096), 1, 0x400000, 4096).unwrap(); assert!(d.seal()); let _ = d.consume(|_| ()); }",
    );
    assert!(
        valid.status.success(),
        "positive API control failed to compile:\n{}",
        String::from_utf8_lossy(&valid.stderr)
    );
    let _ = fs::remove_dir_all(&root);
}
