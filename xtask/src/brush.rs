// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The `build brush` component and the `shell-brush` qtest selector.
//!
//! brush lives in its own workspace under `userland/brush`, so it is not a
//! member of the root workspace and cannot use `build::run`. This module owns
//! the small amount of glue: the RavenBSD target triple, the dynamic PIE link
//! arguments shared with the rest of userland, the artifact staging path and the
//! qtest case alias.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use raven_elf::{Elf, LoadMode, Machine, plan_load};

use crate::build::Arch;
use crate::process::{CommandSpec, run as run_command};

/// The package and binary built by this component.
const PACKAGE: &str = "brush-shell";
/// The binary name produced by the package.
const BINARY: &str = "brush";

/// The arch-correct staging path for the brush binary.
pub(crate) fn staged_for(arch: Arch) -> String {
    format!("build/{}/brush", arch.as_str())
}

/// Build release brush for one architecture; used by the image/initfs prerequisite path.
pub(crate) fn build_for_arch(root: &Path, arch: Arch) -> Result<u8> {
    build(
        root,
        BuildOptions {
            arch,
            release: true,
            check: false,
        },
    )
}

/// The RavenBSD target triple for an architecture.
pub(crate) fn target_for(arch: Arch) -> &'static str {
    match arch {
        Arch::X86_64 => "x86_64-unknown-ravenbsd",
        Arch::Aarch64 => "aarch64-unknown-ravenbsd",
        Arch::Riscv64 => "riscv64gc-unknown-ravenbsd",
    }
}

/// Parsed `build brush` options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BuildOptions {
    arch: Arch,
    release: bool,
    check: bool,
}

fn parse_build(args: &[String]) -> Result<BuildOptions> {
    let mut arch = None;
    // The target shell is installed in the boot image; a debug brush carries megabytes of DWARF
    // and no longer fits the ESP. Release is the default, as for the uutils target build.
    let mut release = true;
    let mut check = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--arch" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("build brush: --arch needs a value"))?;
                arch = Some(
                    Arch::parse(value)
                        .ok_or_else(|| anyhow::anyhow!("unknown architecture `{value}`"))?,
                );
            }
            "--release" => release = true,
            "--debug" => release = false,
            "--check" => check = true,
            other => bail!("build brush: unknown argument `{other}`"),
        }
        index += 1;
    }
    Ok(BuildOptions {
        arch: arch.ok_or_else(|| anyhow::anyhow!("build brush: --arch is required"))?,
        release,
        check,
    })
}

/// The RUSTFLAGS link plan for one architecture.
///
/// Brush is a std program; the other dynamic userland programs are `no_std` and enter through
/// `raven-rt`, so they supply their own `_start`. A std binary keeps the C startup handoff, which
/// for a PIE is the libc pack's `Scrt1.o` (FreeBSD `lib/csu/*/Scrt1.S` behaviour: `_start` ->
/// `__raven_libc_start`). Every other flag comes from the shared dynamic user recipe in
/// `build::rustflags_for`, so no per-arch linker flag is invented here. The RavenBSD target
/// defaults to `crt-static`; disabling that feature is what makes rustc emit the dynamic PIE
/// link instead of `--no-dynamic-linker`.
pub(crate) fn link_plan(root: &Path, arch: Arch) -> String {
    let scrt = root.join("build").join(arch.as_str()).join("Scrt1.o");
    let shared =
        crate::build::rustflags_string(crate::build::Component::User, arch, root, None, true);
    format!(
        "--cfg getrandom_backend=\"custom\" -C strip=symbols -C target-feature=-crt-static \
         -C link-arg={} {shared}",
        scrt.display()
    )
}

fn machine_for(arch: Arch) -> Machine {
    match arch {
        Arch::X86_64 => Machine::X86_64,
        Arch::Aarch64 => Machine::Aarch64,
        Arch::Riscv64 => Machine::Riscv64,
    }
}

/// Run the real `raven-elf` load planner on a staged artifact.
///
/// The kernel exec path and `raven-spawn` both plan with `LoadMode::Copy`: a valid image may
/// end a file-backed segment in a partial page, which the loader copies and zero-fills. The
/// planner must match that contract, not the stricter `Strict` mode.
pub(crate) fn verify_load_plan(path: &Path, arch: Arch) -> Result<()> {
    // Mirrors raven-abi's user end; spawn parses at `0..USER_END`.
    const USER_END: u64 = 0x0000_7FFF_FFFF_F000;
    const PAGE: u64 = 4096;
    let bytes = std::fs::read(path)
        .with_context(|| format!("cannot read user artifact {}", path.display()))?;
    let elf = Elf::parse(&bytes, machine_for(arch), 0..USER_END)
        .map_err(|error| anyhow::anyhow!("{}: ELF parse failed: {error:?}", path.display()))?;
    let plan = plan_load(&elf, PAGE, LoadMode::Copy)
        .map_err(|error| anyhow::anyhow!("{}: load plan = Err({error:?})", path.display()))?;
    println!("{}: load plan = Ok({})", path.display(), plan.count());
    Ok(())
}

/// Intercept `build brush` before the generic component parser sees it.
pub(crate) fn try_run(args: &[String]) -> Option<Result<u8>> {
    if args.first().map(String::as_str) != Some("build")
        || args.get(1).map(String::as_str) != Some("brush")
    {
        return None;
    }
    Some(run_build(&args[2..]))
}

fn run_build(args: &[String]) -> Result<u8> {
    let options = parse_build(args)?;
    let cwd = std::env::current_dir().context("cannot determine the current directory")?;
    let root = crate::repo::find_root(&cwd)?;
    build(&root, options)
}

fn brush_command(root: &Path, cargo_args: Vec<String>, flags: String) -> CommandSpec {
    // Brush only uses uucore's printf formatter. Its default multicall build
    // embeds locales from every adjacent uu_* package in the Cargo registry.
    CommandSpec::new("cargo", cargo_args, root)
        .env("UUCORE_TARGET_UTIL", "brush")
        .env("RUSTFLAGS", flags)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
}

fn build(root: &Path, options: BuildOptions) -> Result<u8> {
    if options.check {
        let staged = root.join(staged_for(options.arch));
        if !staged.is_file() {
            bail!("brush artifact is missing: {}", staged.display());
        }
        verify_load_plan(&staged, options.arch)?;
        return Ok(0);
    }

    let manifest = root.join("userland/brush/Cargo.toml");
    if !manifest.is_file() {
        bail!(
            "userland/brush is not vendored (missing {})",
            manifest.display()
        );
    }
    let libc_dir = root.join("build").join(options.arch.as_str());
    let scrt1 = libc_dir.join("Scrt1.o");
    let libc_so = libc_dir.join("sysroot/lib/libc.so.1");
    for required in [&scrt1, &libc_so] {
        if !required.is_file() {
            bail!(
                "missing {}; run `cargo xtask libc-pack --arch {}` first",
                required.display(),
                options.arch.as_str()
            );
        }
    }

    let target = target_for(options.arch);
    let target_dir = root
        .join("build/cargo")
        .join(format!("brush-{}", options.arch.as_str()));
    let flags = link_plan(root, options.arch);
    let mut cargo_args = vec![
        "+ravenbsd".to_string(),
        "build".to_string(),
        "--locked".to_string(),
        "--manifest-path".to_string(),
        manifest.display().to_string(),
        "-p".to_string(),
        PACKAGE.to_string(),
        "--bin".to_string(),
        BINARY.to_string(),
        "--target".to_string(),
        target.to_string(),
        "--no-default-features".to_string(),
        "--features".to_string(),
        "basic,reedline,minimal".to_string(),
        "--target-dir".to_string(),
        target_dir.display().to_string(),
    ];
    if options.release {
        cargo_args.push("--release".to_string());
    }
    let code = run_command(&brush_command(root, cargo_args, flags))?;
    if code != 0 {
        return Ok(u8::from(code != 0));
    }

    let profile = if options.release { "release" } else { "debug" };
    let artifact = target_dir.join(target).join(profile).join(BINARY);
    if !artifact.is_file() {
        bail!(
            "brush built but the artifact is missing: {}",
            artifact.display()
        );
    }
    let staged = root.join(staged_for(options.arch));
    copy(&artifact, &staged)?;
    // The precompiled aarch64 std carries text relocations; the shared build path rewrites them
    // the same way for every dynamic user program, because the loader rejects `DF_TEXTREL`.
    if options.arch == Arch::Aarch64 {
        crate::build::patch_aarch64_textrel(&staged)?;
    }
    verify_load_plan(&staged, options.arch)?;
    println!("{}", staged.display());
    Ok(0)
}

fn copy(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    std::fs::copy(source, destination).with_context(|| {
        format!(
            "cannot copy {} to {}",
            source.display(),
            destination.display()
        )
    })?;
    Ok(())
}

/// Map the short qtest name to the payload under `tests/brush/`.
///
/// The qtest resolver only scans `tests/qtest/cases`; the brush payload lives
/// in the ticket's Owns path, so an explicit path is passed through.
pub(crate) fn rewrite_qtest(args: Vec<String>) -> Vec<String> {
    let mut args = args;
    if args.first().map(String::as_str) != Some("qtest") {
        return args;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--case")
        && args.get(index + 1).map(String::as_str) == Some("shell-brush")
    {
        args[index + 1] = PathBuf::from("tests/brush/shell-brush.toml")
            .display()
            .to_string();
    }
    args
}

#[cfg(test)]
#[path = "brush_ut.rs"]
mod tests;
