// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! LC-38: the public AArch64 `sigsetjmp` wrapper must keep `x30`, the caller continuation,
//! across the `sigmask_ptr` helper call. The host cannot execute AArch64 assembly, so this row
//! cross-compiles the real wrapper for the packed target and inspects the emitted instructions,
//! the same mechanism as `va/trampoline_ut.rs`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

#[cfg(not(target_os = "none"))]
mod aarch64_return {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Locate a disassembler: `LLVM_OBJDUMP`, then `PATH`.
    fn objdump() -> PathBuf {
        if let Ok(value) = std::env::var("LLVM_OBJDUMP") {
            return PathBuf::from(value);
        }
        let found = Command::new("llvm-objdump").arg("--version").output();
        assert!(
            matches!(found, Ok(output) if output.status.success()),
            "llvm-objdump is required for the AArch64 sigsetjmp row"
        );
        PathBuf::from("llvm-objdump")
    }

    /// A throw-away directory for one cross-compilation.
    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("raven-libc-{name}-{}", std::process::id()))
    }

    /// Compile one `#![no_std]` source for the packed AArch64 target and return the object.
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
            "rustc rejected the AArch64 probe: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        object
    }

    /// The disassembly body of one symbol.
    fn body(text: &str, symbol: &str) -> String {
        let marker = format!("<{symbol}>:");
        let start = text
            .find(&marker)
            .unwrap_or_else(|| panic!("missing {symbol}:\n{text}"));
        let rest = &text[start..];
        let end = rest.find("\n\n").unwrap_or(rest.len());
        rest[..end].to_string()
    }

    /// The initial return from `sigsetjmp` continues at the caller's instruction after the call.
    ///
    /// `x30` holds that continuation on AArch64. The wrapper must save it before the
    /// `bl sigmask_ptr` and restore it before the tail branch, exactly as FreeBSD
    /// `lib/libc/aarch64/gen/setjmp.S::ENTRY(setjmp)` saves `x0` and `lr`.
    #[test]
    fn sigsetjmp_preserves_the_caller_return_address() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let wrapper = manifest.join("src/setjmp/sigsetjmp.rs");
        let source = format!(
            "#![no_std]\n\
             #![allow(unexpected_cfgs)]\n\
             pub extern \"C\" fn sigmask_ptr() -> *mut u64 {{ core::ptr::null_mut() }}\n\
             #[path = \"{}\"]\n\
             mod wrapper;\n",
            wrapper.display()
        );
        let object = compile(&source, "sigsetjmp-wrapper");
        let output = Command::new(objdump())
            .arg("-d")
            .arg("--no-show-raw-insn")
            .arg(&object)
            .output()
            .expect("run llvm-objdump");
        assert!(
            output.status.success(),
            "llvm-objdump failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let sigsetjmp = body(&text, "sigsetjmp");
        let flat = sigsetjmp.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("stp x29, x30, [sp, #-16]!"),
            "sigsetjmp does not save the caller link register x30:\n{sigsetjmp}"
        );
        assert!(
            flat.contains("ldp x29, x30, [sp], #16"),
            "sigsetjmp does not restore the caller link register x30:\n{sigsetjmp}"
        );
        assert!(
            flat.contains("bl "),
            "sigsetjmp no longer calls the mask helper:\n{sigsetjmp}"
        );
    }
}
