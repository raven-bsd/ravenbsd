// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `__cxa_atexit` carries the same exception specification as the C++ ABI header.
//!
//! GCC 14.2 `libstdc++-v3/libsupc++/cxxabi.h` lines 129/131 declare
//! `__cxa_atexit(void (*)(void*), void*, void*) _GLIBCXX_NOTHROW`, which is `noexcept`
//! since C++11. A translation unit that includes both declarations must compile: a C++
//! redeclaration with a different exception specification is ill-formed.

use std::path::PathBuf;
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../.."))
}

fn clangxx() -> String {
    std::env::var("RAVEN_CLANGXX").unwrap_or_else(|_| "clang++".to_string())
}

fn resource_include() -> PathBuf {
    let output = Command::new(clangxx())
        .args(["-print-resource-dir"])
        .output()
        .unwrap_or_else(|error| panic!("cannot run {}: {error}", clangxx()));
    assert!(
        output.status.success(),
        "clang++ -print-resource-dir failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let directory = String::from_utf8_lossy(&output.stdout);
    PathBuf::from(directory.trim()).join("include")
}

fn include_args() -> Vec<String> {
    let root = repo_root();
    vec![
        "--target=x86_64-unknown-ravenbsd".to_string(),
        "-nostdinc".to_string(),
        "-isystem".to_string(),
        resource_include().display().to_string(),
        "-isystem".to_string(),
        root.join("libc/ravenlibc/abi/generated/include")
            .display()
            .to_string(),
        "-isystem".to_string(),
        root.join("libc/ravenlibc/include").display().to_string(),
        "-isystem".to_string(),
        root.join("libc/ravenlibc/arch/x86_64/include")
            .display()
            .to_string(),
    ]
}

#[test]
fn cxa_atexit_declaration_matches_the_cpp_abi() {
    let source = r#"
#include <stdlib.h>

extern "C" int __cxa_atexit(void (*)(void *), void *, void *) noexcept;
extern "C" int __cxa_thread_atexit_impl(void (*)(void *), void *, void *) noexcept;

int main() { return 0; }
"#;

    let directory = std::env::temp_dir().join(format!("raven-k600-cxxabi-{}", std::process::id()));
    std::fs::create_dir_all(&directory)
        .unwrap_or_else(|error| panic!("cannot create {}: {error}", directory.display()));
    let path = directory.join("cxxabi.cpp");
    std::fs::write(&path, source)
        .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));

    let output = Command::new(clangxx())
        .args(include_args())
        .args(["-std=c++17", "-Wall", "-Wextra", "-Werror", "-fsyntax-only"])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap_or_else(|error| panic!("cannot run {}: {error}", clangxx()));
    let _ = std::fs::remove_file(&path);

    assert!(
        output.status.success(),
        "the C++ ABI redeclaration does not match <stdlib.h>: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
