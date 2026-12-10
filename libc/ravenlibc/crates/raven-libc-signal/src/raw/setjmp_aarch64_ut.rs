// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! LC-37 test: the public AArch64 `setjmp`/`longjmp` entry points serve hard-float C
//! callers, so they must save and restore the AAPCS64 callee-saved `d8`-`d15` registers.
//!
//! The product artifact is built for `aarch64-unknown-none-softfloat`, so the host cannot
//! execute the assembly. This row cross-compiles the real `setjmp_aarch64.rs` for that
//! target and reads `llvm-objdump -d`, the same mechanism the S1006 AArch64 ABI rows use.

use std::path::{Path, PathBuf};
use std::process::Command;

fn objdump() -> PathBuf {
    if let Ok(value) = std::env::var("LLVM_OBJDUMP") {
        return PathBuf::from(value);
    }
    let found = Command::new("llvm-objdump").arg("--version").output();
    assert!(
        matches!(found, Ok(output) if output.status.success()),
        "llvm-objdump is required for the AArch64 setjmp row"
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
        "rustc rejected the AArch64 setjmp probe: {}",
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

/// The `__rl_setjmp` body must write `d8`-`d15` into the reserved slots at 112..168 so that
/// a nonlocal jump cannot leave another frame's callee-saved FP values behind.
#[test]
fn aarch64_setjmp_preserves_callee_saved_fp() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = format!(
        "#![no_std]\n\
         #[path = \"{}\"]\n\
         mod aarch64_context_setjmp;\n",
        manifest.join("src/raw/setjmp_aarch64.rs").display()
    );
    let object = compile(&source, "setjmp-fp");
    let flat = flat(&disassemble(&object));

    let save = flat
        .find("<__rl_setjmp>:")
        .unwrap_or_else(|| panic!("__rl_setjmp is missing:\n{flat}"));
    let longjmp = flat
        .find("<__rl_longjmp>:")
        .unwrap_or_else(|| panic!("__rl_longjmp is missing:\n{flat}"));
    assert!(
        save < longjmp,
        "__rl_setjmp must precede __rl_longjmp:\n{flat}"
    );
    let saver = &flat[save..longjmp];
    let restorer = &flat[longjmp..];

    for (store, offset) in [
        ("stp d8, d9, [x0, #112]", 112),
        ("stp d10, d11, [x0, #128]", 128),
        ("stp d12, d13, [x0, #144]", 144),
        ("stp d14, d15, [x0, #160]", 160),
    ] {
        assert!(
            saver.contains(store),
            "setjmp does not save the callee-saved FP pair at {offset}:\n{saver}"
        );
    }
    for (load, offset) in [
        ("ldp d8, d9, [x0, #112]", 112),
        ("ldp d10, d11, [x0, #128]", 128),
        ("ldp d12, d13, [x0, #144]", 144),
        ("ldp d14, d15, [x0, #160]", 160),
    ] {
        assert!(
            restorer.contains(load),
            "longjmp does not restore the callee-saved FP pair at {offset}:\n{restorer}"
        );
    }
}
