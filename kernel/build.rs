// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Build script for the kernel: selects the linker script, fixes the page size and passes the
//! build id through to the panic banner (S04). It also checks that the link address hard-coded in
//! the linker script matches the `raven-abi` memory layout contract of the target architecture.

use std::env;
use std::fs;
use std::path::PathBuf;

#[path = "../crates/raven-fb/fontgen/mod.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod fontgen;

/// Higher-half virtual base of the kernel image written into `linker/<arch>.ld`.
const LINK_BASE: u64 = 0xFFFF_FFFF_8020_0000;
/// Offset from `raven_abi::layout::<arch>::KERNEL_IMAGE_BASE` to the link base above.
const IMAGE_OFFSET: u64 = 0x20_0000;

fn main() {
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH must be set");
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let pi4 = arch == "aarch64" && env::var_os("RAVEN_PI4").is_some();

    let (linker_script, expected) = match arch.as_str() {
        "x86_64" => (
            "linker/x86_64.ld",
            raven_abi::layout::x86_64::KERNEL_IMAGE_BASE + IMAGE_OFFSET,
        ),
        "aarch64" if pi4 => (
            "linker/aarch64-pi4.ld",
            raven_abi::layout::aarch64::KERNEL_IMAGE_BASE + IMAGE_OFFSET,
        ),
        "aarch64" => (
            "linker/aarch64.ld",
            raven_abi::layout::aarch64::KERNEL_IMAGE_BASE + IMAGE_OFFSET,
        ),
        other => panic!("raven-kernel: no linker script for target architecture '{other}'"),
    };

    println!(
        "cargo:rustc-link-arg-bins=-T{}",
        manifest_dir.join(linker_script).display()
    );
    println!("cargo:rerun-if-changed={linker_script}");
    if pi4 {
        println!("cargo:rustc-cfg=raven_pi4");
    }
    println!("cargo:rustc-check-cfg=cfg(raven_pi4)");
    println!("cargo:rerun-if-env-changed=RAVEN_PI4");
    println!("cargo:rustc-link-arg-bins=-zmax-page-size=4096");
    println!("cargo:rustc-link-arg-bins=--gc-sections");
    // The workspace release profile strips all symbols, but the S01 acceptance checks `nm` and
    // later kernel backtraces (S04+) need the symbol table. This last link argument downgrades the
    // strip to debug information only.
    println!("cargo:rustc-link-arg-bins=--strip-debug");

    let build_id = env::var("RAVEN_BUILD_ID").unwrap_or_else(|_| String::from("dev"));
    println!("cargo:rustc-env=RAVEN_BUILD_ID={build_id}");
    println!("cargo:rerun-if-env-changed=RAVEN_BUILD_ID");

    // The policy is part of the kernel build. An initfs package cannot supply its own trust root.
    println!("cargo:rerun-if-env-changed=RAVEN_BOOT_MODULE_POLICY");
    let policy = env::var_os("RAVEN_BOOT_MODULE_POLICY").map_or_else(Vec::new, |path| {
        println!("cargo:rerun-if-changed={}", PathBuf::from(&path).display());
        fs::read(path).expect("read boot module policy")
    });
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(out.join("boot-module-policy"), policy).expect("embed boot module policy");

    // The raw-included crates/raven-fb font module resolves generated tables from this crate's
    // OUT_DIR; generate the same selected Terminus strikes here so the kernel needs no external
    // build tool or pre-generated source file.
    let root = manifest_dir
        .parent()
        .expect("kernel manifest has a repository root");
    let font_dir = root.join("crates/raven-fb/terminus");
    if let Err(error) = fontgen::generate(&font_dir, &out) {
        panic!("raven-kernel: Terminus BDF conversion failed: {error}");
    }
    println!("cargo:rerun-if-changed=../crates/raven-fb/fontgen/mod.rs");
    for path in fontgen::source_paths(&font_dir) {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    if LINK_BASE != expected {
        panic!(
            "raven-kernel: linker script base {LINK_BASE:#018x} does not match \
             raven-abi KERNEL_IMAGE_BASE + {IMAGE_OFFSET:#x} = {expected:#018x}"
        );
    }
}
