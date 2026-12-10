// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! LC-37 test: `swapcontext` saved the caller's `x19`-`x21` only after overwriting them
//! with its own bookkeeping, so the stored context held the bookkeeping instead of the
//! caller's callee-saved registers.
//!
//! The host cannot execute the AArch64 assembly; this row cross-compiles the real
//! `context_aarch64.rs` for the packed soft-float target and reads `llvm-objdump -d`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn objdump() -> PathBuf {
    if let Ok(value) = std::env::var("LLVM_OBJDUMP") {
        return PathBuf::from(value);
    }
    let found = Command::new("llvm-objdump").arg("--version").output();
    assert!(
        matches!(found, Ok(output) if output.status.success()),
        "llvm-objdump is required for the AArch64 swapcontext row"
    );
    PathBuf::from("llvm-objdump")
}

fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("raven-libc-{name}-{}", std::process::id()))
}

fn compile(source: &str, name: &str) -> PathBuf {
    let directory = scratch(name);
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("create scratch directory");
    let source_path = directory.join(format!("{name}.rs"));
    std::fs::write(&source_path, source).expect("write the cross-compile source");
    let object = directory.join(format!("{name}.o"));
    let output = Command::new("rustc")
        .arg("--edition")
        .arg("2024")
        .arg("--target")
        .arg("aarch64-unknown-none-softfloat")
        .arg("--crate-type")
        .arg("lib")
        .arg("--emit")
        .arg("obj")
        .arg("-o")
        .arg(&object)
        .arg(&source_path)
        .output()
        .expect("run rustc");
    assert!(
        output.status.success(),
        "rustc rejected the AArch64 context probe: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    object
}

fn disassemble(object: &Path) -> String {
    let output = Command::new(objdump())
        .arg("-d")
        .arg("--no-show-raw-insn")
        .arg(object)
        .output()
        .expect("run llvm-objdump");
    assert!(
        output.status.success(),
        "llvm-objdump failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `swapcontext` must call the context saver with the caller's `x19`-`x21` still live.
/// Its own `oucp`/`ucp`/return-address bookkeeping therefore belongs on the stack, not in
/// the callee-saved registers the saver stores.
#[test]
fn swapcontext_saves_caller_x19_x21() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = format!(
        "#![no_std]\n\
         #[path = \"{}\"]\n\
         mod aarch64_context_swap;\n",
        manifest.join("src/raw/context_aarch64.rs").display()
    );
    let object = compile(&source, "context-swap");
    let text = disassemble(&object);

    let block = text
        .split("\n\n")
        .find(|block| block.contains("<__rl_swapcontext>:"))
        .unwrap_or_else(|| panic!("__rl_swapcontext is missing:\n{text}"));
    let body = flat(block);

    assert!(
        body.contains("bl "),
        "swapcontext does not call the context saver:\n{body}"
    );
    for write in ["mov x19", "mov x20", "mov x21"] {
        assert!(
            !body.contains(write),
            "swapcontext clobbers a caller callee-saved register before the saver: {write}\n{body}"
        );
    }
    assert!(
        body.contains("stp x0, x1, [sp"),
        "swapcontext must keep oucp/ucp on the stack while the saver runs:\n{body}"
    );
}
