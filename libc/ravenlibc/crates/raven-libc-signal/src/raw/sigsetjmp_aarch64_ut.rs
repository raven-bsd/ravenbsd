// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! LC-38: the AArch64 jump tail must save and restore the kernel's authoritative signal mask,
//! not the libc `Pthread.sigmask` mirror. The host cannot execute AArch64 assembly, so this
//! row cross-compiles the real backend for the packed target and inspects the emitted
//! instructions and relocations.
//!
//! This file is hosted from the x86-64 raw module because that is the raw assembly module the
//! host test build compiles; the AArch64 module itself only exists on the AArch64 target.

#[cfg(not(target_os = "none"))]
mod aarch64_kernel_mask {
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

    /// Run `rustc` and fail the row with its stderr when it rejects the probe.
    fn run_rustc(source: &Path, directory: &Path, arguments: &[&str], output: &Path) {
        let result = Command::new("rustc")
            .args(arguments)
            .arg("-o")
            .arg(output)
            .arg(source)
            .current_dir(directory)
            .output()
            .expect("run rustc");
        assert!(
            result.status.success(),
            "rustc rejected the AArch64 probe: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    /// Compile the two dependency stubs the backend names, then the real backend.
    fn compile_backend() -> PathBuf {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let backend = manifest.join("src/raw/sigsetjmp_aarch64.rs");
        let directory =
            std::env::temp_dir().join(format!("raven-libc-signal-backend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("create scratch directory");

        let abi = directory.join("abi.rs");
        std::fs::write(
            &abi,
            "#![no_std]\n\
             pub mod generated { pub mod signal { pub const SIG_SETMASK: i32 = 3; } }\n",
        )
        .expect("write the ABI stub");
        let abi_rlib = directory.join("libraven_libc_abi.rlib");
        run_rustc(
            &abi,
            &directory,
            &[
                "--edition",
                "2024",
                "--target",
                "aarch64-unknown-none-softfloat",
                "--crate-name",
                "raven_libc_abi",
                "--crate-type",
                "rlib",
            ],
            &abi_rlib,
        );

        let sys = directory.join("sys.rs");
        std::fs::write(
            &sys,
            "#![no_std]\n\
             pub mod signal {\n\
             pub fn sigprocmask(_how: i32, _set: Option<u64>, _old: Option<&mut u64>)\n\
             \x20   -> Result<(), ()> { Ok(()) }\n\
             }\n",
        )
        .expect("write the sys stub");
        let sys_rlib = directory.join("libraven_libc_sys.rlib");
        run_rustc(
            &sys,
            &directory,
            &[
                "--edition",
                "2024",
                "--target",
                "aarch64-unknown-none-softfloat",
                "--crate-name",
                "raven_libc_sys",
                "--crate-type",
                "rlib",
            ],
            &sys_rlib,
        );

        let probe = directory.join("probe.rs");
        std::fs::write(
            &probe,
            format!(
                "#![no_std]\n\
                 #![allow(unexpected_cfgs)]\n\
                 extern crate raven_libc_abi;\n\
                 extern crate raven_libc_sys;\n\
                 mod raw {{\n\
                 \x20   pub const JMP_SS_OFFSET: usize = 264;\n\
                 \x20   #[path = \"{}\"]\n\
                 \x20   mod sigsetjmp_aarch64;\n\
                 }}\n",
                backend.display()
            ),
        )
        .expect("write the backend probe");
        let object = directory.join("backend.o");
        let extern_abi = format!("raven_libc_abi={}", abi_rlib.display());
        let extern_sys = format!("raven_libc_sys={}", sys_rlib.display());
        run_rustc(
            &probe,
            &directory,
            &[
                "--edition",
                "2024",
                "--target",
                "aarch64-unknown-none-softfloat",
                "--crate-type",
                "lib",
                "--emit",
                "obj",
                "--extern",
                extern_abi.as_str(),
                "--extern",
                extern_sys.as_str(),
            ],
            &object,
        );
        object
    }

    /// The disassembly body of one symbol, including its relocation lines.
    fn body(text: &str, symbol: &str) -> String {
        let marker = format!("<{symbol}>:");
        let start = text
            .find(&marker)
            .or_else(|| text.find(&format!("::{symbol}>:")))
            .unwrap_or_else(|| panic!("missing {symbol}:\n{text}"));
        let rest = &text[start..];
        let end = rest.find("\n\n").unwrap_or(rest.len());
        rest[..end].to_string()
    }

    /// Collapse the instruction whitespace so the assertions are layout independent.
    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// A `siglongjmp` with saved-mask semantics restores the kernel authoritative mask.
    ///
    /// The tail runs in the returned-to context, so it cannot use the `Pthread.sigmask`
    /// mirror alone: it must hand the saved `__ss` word to the `SIGPROCMASK` path. The row
    /// checks the tail call, the `__ss` offset and the kernel call in the helper; the
    /// `savemask == 0` entry still branches straight to `__rl_setjmp`.
    #[test]
    fn siglongjmp_restores_kernel_mask() {
        let object = compile_backend();
        let output = Command::new(objdump())
            .arg("-dr")
            .arg("--demangle")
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

        let entry = body(&text, "__rl_sigsetjmp");
        assert!(
            flat(&entry).contains("cbz x1"),
            "sigsetjmp must keep the savemask==0 path separate:\n{entry}"
        );

        let tail = body(&text, "__rl_sigsetjmp_tail");
        assert!(
            flat(&tail).contains("sigsetjmp_tail_rust"),
            "the jump tail does not call the kernel-mask tail helper:\n{tail}"
        );

        let helper = body(&text, "sigsetjmp_tail_rust");
        assert!(
            flat(&helper).contains("#264"),
            "the tail helper does not use the saved __ss at offset 264:\n{helper}"
        );
        assert!(
            flat(&helper).contains("read_mask") || flat(&helper).contains("install_mask"),
            "the tail helper does not choose the read/install mask path:\n{helper}"
        );
        assert!(
            flat(&text).contains("sigprocmask"),
            "the tail helper does not reach the kernel SIGPROCMASK path:\n{helper}"
        );
    }
}
