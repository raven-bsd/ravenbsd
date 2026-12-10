// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Unit tests of the trampoline macro (`trampoline.rs`): the macro must assemble on the host
//! and pass the named arguments plus the `va_list` to the target unchanged.
//!
//! The real calling-convention differential lives in `tests/libc/va` (the host test crate);
//! this file only proves that the macro expands, that the symbol is defined and that the
//! generated stub calls the target with the expected `va_list`. The AArch64 row additionally
//! cross-compiles the real macro for the packed target and reads its disassembly, because the
//! public `printf` family must save the hard-float vector argument registers even though the
//! Raven artifact itself is built for `aarch64-unknown-none-softfloat`.

#[cfg(target_arch = "x86_64")]
mod probe {
    use crate::va::VaReaderExt;
    use crate::va::sysv_x86_64::{SysvReader, VaListSysV};

    /// The `v*` target of the probe stub: `sum` of the three named words plus the first
    /// integer argument of the list.
    pub extern "C" fn target(a: usize, b: usize, c: usize, ap: *mut VaListSysV) -> i32 {
        // SAFETY: the stub built the list in its own frame and passes a pointer to it.
        let mut reader = unsafe { SysvReader::from_ptr(ap) };
        let variadic = reader.next_i32();
        let sum = a.wrapping_add(b).wrapping_add(c);
        // SAFETY: `sum` is a small bounded counter here.
        i32::try_from(sum).unwrap_or(0).wrapping_add(variadic)
    }
}

#[cfg(target_arch = "x86_64")]
crate::raven_variadic!(prefix: "t_", export: "probe", target: probe::target, named: 3);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    /// The stub the macro above defines.
    fn t_probe(a: usize, b: usize, c: usize, ...) -> i32;
}

#[test]
#[cfg(target_arch = "x86_64")]
fn the_stub_passes_named_arguments_and_builds_a_list() {
    // SAFETY: the format-free probe target expects three words and one integer argument,
    // which is exactly what this call passes.
    let result = unsafe { t_probe(1, 2, 3, 42i32) };
    assert_eq!(result, 6 + 42);
}

#[test]
fn the_named_bound_is_what_the_abi_allows() {
    assert_eq!(crate::va::MAX_NAMED_X86_64, 5);
    assert_eq!(crate::va::MAX_NAMED_OTHER, 7);
}

/// Cross-compilation helpers for the AArch64 ABI rows.
///
/// The product artifact is built for `aarch64-unknown-none-softfloat`, so the host build of
/// this crate cannot execute the AArch64 assembly. The rows compile the real macro source for
/// that target and inspect the object with `llvm-objdump`, the same mechanism as
/// `tests/libc/va/tests/golden.rs`.
#[cfg(not(target_os = "none"))]
mod aarch64_fp_abi {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Locate a disassembler: `LLVM_OBJDUMP`, then `PATH`.
    pub fn objdump() -> PathBuf {
        if let Ok(value) = std::env::var("LLVM_OBJDUMP") {
            return PathBuf::from(value);
        }
        let found = Command::new("llvm-objdump").arg("--version").output();
        assert!(
            matches!(found, Ok(output) if output.status.success()),
            "llvm-objdump is required for the AArch64 ABI rows"
        );
        PathBuf::from("llvm-objdump")
    }

    /// A throw-away directory for one cross-compilation.
    pub fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("raven-libc-{name}-{}", std::process::id()))
    }

    /// Compile one `#![no_std]` source for the packed AArch64 target and return the object.
    pub fn compile(source: &str, name: &str, cfgs: &[&str]) -> PathBuf {
        let directory = scratch(name);
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("create scratch directory");
        let source_path = directory.join(format!("{name}.rs"));
        std::fs::write(&source_path, source).expect("write the cross-compile source");
        let object = directory.join(format!("{name}.o"));
        let mut command = Command::new("rustc");
        command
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
            .arg(&source_path);
        for cfg in cfgs {
            command.arg("--cfg").arg(cfg);
        }
        let output = command.output().expect("run rustc");
        assert!(
            output.status.success(),
            "rustc rejected the AArch64 probe: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        object
    }

    /// Disassemble one object to text.
    pub fn disassemble(object: &Path) -> String {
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

    /// Collapse the instruction whitespace so the assertions are layout independent.
    pub fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The public variadic entry must save `d0`-`d7` and start `vr_offs` at the hard-float
    /// register area, even when the Rust artifact itself is built for the soft-float target.
    #[test]
    fn aarch64_variadic_fp_reads_d0() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let trampoline = manifest.join("src/va/trampoline.rs");
        let source = format!(
            "#![no_std]\n\
             #![allow(unexpected_cfgs)]\n\
             #[path = \"{}\"]\n\
             mod trampoline;\n\
             unsafe extern \"C\" {{\n    fn vdemo(a: usize, b: usize, c: usize, ap: *mut u8) -> i32;\n}}\n\
             crate::raven_variadic!(prefix: \"t_\", export: \"snprintf\", target: vdemo, named: 3);\n",
            trampoline.display()
        );
        let object = compile(
            &source,
            "variadic-fp",
            &["raven_va_verified_aarch64", "raven_va_c_hardfloat"],
        );
        let text = disassemble(&object);
        let flat = flat(&text);
        assert!(text.contains("<t_snprintf>"), "stub missing:\n{text}");
        let frame = flat
            .find("stp x29, x30, [sp, #-240]!")
            .unwrap_or_else(|| panic!("stub frame missing:\n{text}"));
        let spill = flat
            .find("stp q0, q1, [sp, #80]")
            .unwrap_or_else(|| panic!("vector argument area is not saved:\n{text}"));
        assert!(
            frame < spill,
            "the frame must be allocated before the vector area is written:\n{text}"
        );
        assert!(
            flat.contains("stp q6, q7, [sp, #176]"),
            "the vector argument area is incomplete:\n{text}"
        );
        assert!(
            flat.contains("mov w9, #-128"),
            "vr_offs must start at -128 (eight vector slots):\n{text}"
        );
        assert!(
            flat.contains("str w9, [sp, #236]"),
            "vr_offs is not stored in the va_list:\n{text}"
        );
    }
}

// `stdlib` (and therefore `strtod_l.rs`) is target-only, so its public return-ABI row is
// hosted here, next to the other AArch64 C-boundary rows.
#[cfg(not(target_os = "none"))]
#[path = "../stdlib/strtod_l_ut.rs"]
mod aarch64_fp_abi_strtod;
