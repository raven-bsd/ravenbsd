// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Addon-binary freshness for `cargo xtask image`.
//!
//! The release image stages prebuilt addon binaries such as `build/ssh/x86_64/bin/sshd`. The
//! profile's `generated = true` entries are not rebuilt by the image step, so a binary linked
//! against an older libc archive or an older addon source can be packed silently. This module
//! refuses the image when a staged addon binary is older than its addon sources, the Raven libc
//! archive/crt objects, or the addon's own staged sysroot.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};

use crate::build::Arch;
use crate::process::{CommandSpec, run as run_command};
use crate::profiles::Profile;

/// Compile the optional monitor when the resolved image profile requests it.
pub(crate) fn build_rtop(root: &Path, arch: Arch) -> Result<()> {
    let target = crate::brush::target_for(arch);
    let target_dir = root
        .join("build/cargo")
        .join(format!("rtop-{}", arch.as_str()));
    let code = run_command(
        &CommandSpec::new(
            "cargo",
            vec![
                "+ravenbsd".into(),
                "build".into(),
                "--locked".into(),
                "--release".into(),
                "--manifest-path".into(),
                "addons/rtop/Cargo.toml".into(),
                "--target".into(),
                target.into(),
                "--target-dir".into(),
                target_dir.display().to_string(),
            ],
            root,
        )
        .env("RUSTFLAGS", crate::brush::link_plan(root, arch))
        .env_remove("CARGO_ENCODED_RUSTFLAGS"),
    )?;
    if code != 0 {
        bail!("rtop addon build failed with exit code {code}");
    }
    let stage = root.join("build").join(arch.as_str()).join("rtop");
    fs::copy(target_dir.join(target).join("release/rtop"), &stage)
        .with_context(|| format!("stage rtop at {}", stage.display()))?;
    if arch == Arch::Aarch64 {
        crate::build::verify_aarch64_pie(&stage)?;
    }
    crate::brush::verify_load_plan(&stage, arch)
}

/// Compile and stage the generic Raven Setup TUI frontend.
pub(crate) fn build_setup_tui(root: &Path, arch: Arch, release: bool) -> Result<()> {
    let target = crate::brush::target_for(arch);
    let target_dir = root
        .join("build/cargo")
        .join(format!("raven-{}", arch.as_str()));
    let mut args = vec![
        "+ravenbsd".into(),
        "build".into(),
        "--locked".into(),
        "--manifest-path".into(),
        "addons/raven-setup-tui/Cargo.toml".into(),
        "--target".into(),
        target.into(),
        "--target-dir".into(),
        target_dir.display().to_string(),
    ];
    if release {
        args.insert(3, "--release".into());
    }
    let code = run_command(
        &CommandSpec::new("cargo", args, root)
            .env("RUSTFLAGS", crate::brush::link_plan(root, arch))
            .env_remove("CARGO_ENCODED_RUSTFLAGS"),
    )?;
    if code != 0 {
        bail!("raven build failed with exit code {code}");
    }
    let profile = if release { "release" } else { "debug" };
    let staged = root.join("build").join(arch.as_str()).join("raven");
    fs::copy(target_dir.join(target).join(profile).join("raven"), &staged)
        .with_context(|| format!("stage raven at {}", staged.display()))?;
    if arch == Arch::Aarch64 {
        crate::build::verify_aarch64_pie(&staged)?;
    }
    crate::brush::verify_load_plan(&staged, arch)
}

/// Parse and run `cargo xtask setup-tui --arch <a> [--release]`.
pub(crate) fn run_setup_tui_cli(root: &Path, args: &[String]) -> Result<()> {
    let mut arch = None;
    let mut release = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--arch" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("setup-tui: --arch needs a value"))?;
                arch =
                    Some(Arch::parse(value).ok_or_else(|| {
                        anyhow::anyhow!("setup-tui: unknown architecture `{value}`")
                    })?);
            }
            "--release" => release = true,
            "--debug" => release = false,
            other => bail!("setup-tui: unknown argument `{other}`"),
        }
        index += 1;
    }
    let arch = arch.ok_or_else(|| anyhow::anyhow!("setup-tui: --arch is required"))?;
    build_setup_tui(root, arch, release)
}

/// Built-in Raven Setup modules: `(module directory name, module package, executable name)`.
pub(crate) const SETUP_MODULES: &[(&str, &str, &str)] = &[
    ("system", "raven-module-system", "system-module"),
    ("time", "raven-module-time", "time-module"),
    ("sound", "raven-module-sound", "sound-module"),
    ("services", "raven-module-services", "services-module"),
    ("telemetry", "raven-module-telemetry", "telemetry-module"),
    ("network", "raven-module-network", "network-module"),
    ("users", "raven-module-users", "users-module"),
    ("security", "raven-module-security", "security-module"),
    ("storage", "raven-module-storage", "storage-module"),
    ("hardware", "raven-module-hardware", "hardware-module"),
    ("packages", "raven-module-packages", "packages-module"),
    ("appearance", "raven-module-appearance", "appearance-module"),
];

/// Compile and stage every built-in Raven Setup module under `build/<arch>/modules/<name>/`.
///
/// Each staged directory contains the immutable `module.toml` and the executable renamed to the
/// manifest's relative `executable` field, ready for `/usr/libexec/raven/modules/<name>/`.
pub(crate) fn build_setup_modules(root: &Path, arch: Arch, release: bool) -> Result<()> {
    let target = crate::brush::target_for(arch);
    let target_dir = root
        .join("build/cargo")
        .join(format!("raven-modules-{}", arch.as_str()));
    let mut args = vec![
        "+ravenbsd".into(),
        "build".into(),
        "--locked".into(),
        "--target".into(),
        target.into(),
        "--target-dir".into(),
        target_dir.display().to_string(),
    ];
    if release {
        args.insert(3, "--release".into());
    }
    for (_, package, _) in SETUP_MODULES {
        args.push("-p".into());
        args.push((*package).into());
    }
    let code = run_command(
        &CommandSpec::new("cargo", args, root)
            .env("RUSTFLAGS", crate::brush::link_plan(root, arch))
            .env_remove("CARGO_ENCODED_RUSTFLAGS"),
    )?;
    if code != 0 {
        bail!("Raven Setup module build failed with exit code {code}");
    }
    let profile = if release { "release" } else { "debug" };
    for (name, package, executable) in SETUP_MODULES {
        let directory = root
            .join("build")
            .join(arch.as_str())
            .join("modules")
            .join(name);
        fs::create_dir_all(&directory)
            .with_context(|| format!("cannot create {}", directory.display()))?;
        let staged = directory.join(executable);
        fs::copy(target_dir.join(target).join(profile).join(package), &staged)
            .with_context(|| format!("stage {package} at {}", staged.display()))?;
        if arch == Arch::Aarch64 {
            crate::build::verify_aarch64_pie(&staged)?;
        }
        crate::brush::verify_load_plan(&staged, arch)?;
        let manifest = root
            .join("userland/servers")
            .join(package)
            .join("module.toml");
        fs::copy(&manifest, directory.join("module.toml"))
            .with_context(|| format!("stage {} at {}", manifest.display(), directory.display()))?;
    }
    Ok(())
}

/// Parse and run `cargo xtask setup-modules --arch <a> [--release]`.
pub(crate) fn run_setup_modules_cli(root: &Path, args: &[String]) -> Result<()> {
    let mut arch = None;
    let mut release = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--arch" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("setup-modules: --arch needs a value"))?;
                arch = Some(Arch::parse(value).ok_or_else(|| {
                    anyhow::anyhow!("setup-modules: unknown architecture `{value}`")
                })?);
            }
            "--release" => release = true,
            "--debug" => release = false,
            other => bail!("setup-modules: unknown argument `{other}`"),
        }
        index += 1;
    }
    let arch = arch.ok_or_else(|| anyhow::anyhow!("setup-modules: --arch is required"))?;
    build_setup_modules(root, arch, release)
}

/// The addon name in a staged source such as `build/ssh/x86_64/bin/sshd`, if any.
#[must_use]
pub(crate) fn addon_of(source: &str) -> Option<&str> {
    let rest = source.strip_prefix("build/")?;
    let (addon, _) = rest.split_once('/')?;
    if addon.is_empty()
        || addon == "cargo"
        || addon == "fixtures"
        || addon == "qtest"
        // The CA bundle is generated from the host trust store after the addon build; it is
        // not a binary linked against the Raven libc and must not be freshness-checked as one.
        || rest.starts_with("tls/certs/")
    {
        None
    } else {
        Some(addon)
    }
}

/// The newest modification time among the paths that exist.
fn newest(inputs: &[PathBuf]) -> Option<(SystemTime, PathBuf)> {
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for path in inputs {
        let Ok(metadata) = fs::metadata(path) else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
            newest = Some((modified, path.clone()));
        }
    }
    newest
}

/// Whether two files exist and hold the same bytes.
fn same_content(left: &Path, right: &Path) -> bool {
    match (fs::read(left), fs::read(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Whether `binary` is older than any input, returning the first newer input.
#[must_use]
pub(crate) fn newer_input(binary: &Path, inputs: &[PathBuf]) -> Option<PathBuf> {
    let Ok(metadata) = fs::metadata(binary) else {
        return None;
    };
    let Ok(built) = metadata.modified() else {
        return None;
    };
    newest(inputs)
        .filter(|(modified, _)| *modified > built)
        .map(|(_, path)| path)
}

/// The first material input newer than the binary.
///
/// A staged libc archive or crt object whose bytes match the addon's own staged sysroot copy is
/// not material: the binary already linked that content, and libc-pack may rewrite the file with
/// the same bytes (a newer mtime only). This keeps the gate from forcing an addon rebuild on
/// every image build.
#[must_use]
pub(crate) fn newer_material_input(
    binary: &Path,
    inputs: &[PathBuf],
    stage_dir: &Path,
    sysroot_lib: &Path,
) -> Option<PathBuf> {
    let material: Vec<PathBuf> = inputs
        .iter()
        .filter(|input| {
            if input.parent() != Some(stage_dir) {
                return true;
            }
            let Some(name) = input.file_name() else {
                return true;
            };
            !same_content(input, &sysroot_lib.join(name))
        })
        .cloned()
        .collect();
    newer_input(binary, &material)
}

/// Whether `binary` is older than any input.
#[cfg(test)]
#[must_use]
pub(crate) fn stale(binary: &Path, inputs: &[PathBuf]) -> bool {
    newer_input(binary, inputs).is_some()
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The addon source tree, the Raven libc archive/crt objects and the addon's staged sysroot.
#[must_use]
pub(crate) fn addon_inputs(root: &Path, addon: &str, arch: &str) -> Vec<PathBuf> {
    let mut inputs = Vec::new();
    files_under(&root.join("addons").join(addon), &mut inputs);
    let stage = root.join("build").join(arch);
    for name in ["libc.a", "crt1.o", "crti.o", "crtn.o", "Scrt1.o", "rcrt1.o"] {
        inputs.push(stage.join(name));
    }
    inputs.push(
        root.join("build")
            .join(addon)
            .join(arch)
            .join("sysroot/usr/lib/libc.a"),
    );
    inputs
}

/// Stage the host CA trust bundle when a profile installs the TLS trust store.
///
/// The bundle is never committed; the helper validates the host PEM, rejects an empty or
/// private-key bundle and writes `build/tls/certs/ca-bundle.pem`. The image then stages that
/// generated file like any other profile data file.
pub(crate) fn ensure_tls_ca_bundle(root: &Path, profile: &Profile) -> Result<()> {
    let requested = profile
        .initfs
        .files
        .iter()
        .any(|file| file.src == "build/tls/certs/ca-bundle.pem");
    if !requested {
        return Ok(());
    }
    let script = root.join("addons/tls/certs/update-bundle.sh");
    if !script.is_file() {
        bail!(
            "profile stages build/tls/certs/ca-bundle.pem but {} is missing",
            script.display()
        );
    }
    let status = std::process::Command::new("sh")
        .arg(&script)
        .arg("--stage")
        .current_dir(root)
        .status()
        .with_context(|| format!("cannot run {}", script.display()))?;
    if !status.success() {
        bail!("TLS CA bundle staging failed ({status})");
    }
    let staged = root.join("build/tls/certs/ca-bundle.pem");
    let data = fs::read(&staged)
        .with_context(|| format!("cannot read staged CA bundle {}", staged.display()))?;
    if !data
        .windows(b"-----BEGIN CERTIFICATE-----".len())
        .any(|window| window == b"-----BEGIN CERTIFICATE-----")
    {
        bail!("staged TLS CA bundle has no PEM certificate");
    }
    if data
        .windows(b"PRIVATE KEY-----".len())
        .any(|window| window == b"PRIVATE KEY-----")
    {
        bail!("staged TLS CA bundle contains a private key");
    }
    Ok(())
}

/// Run the documented build for one add-on when its staged output is missing or stale.
fn rebuild_addon(root: &Path, addon: &str, arch: &str) -> Result<()> {
    let script = root.join("addons").join(addon).join("build.sh");
    if !script.is_file() {
        bail!(
            "staged addon `{addon}` needs rebuilding but {} is missing",
            script.display()
        );
    }
    let mut command = std::process::Command::new("sh");
    if addon == "ssh" && std::env::var_os("RAVEN_WORLD_TARBALLS").is_some() {
        command.env("RAVEN_TLS_READY", "1");
    }
    let status = command
        .arg(&script)
        .arg("--arch")
        .arg(arch)
        .current_dir(root)
        .status()
        .with_context(|| format!("cannot run {}", script.display()))?;
    if !status.success() {
        bail!("addon `{addon}` build failed ({status})");
    }
    Ok(())
}

fn stale_addon(root: &Path, addon: &str, arch_name: &str, source: &str) -> Result<Option<String>> {
    let binary = root.join(source);
    if !binary.is_file() {
        return Ok(Some(format!("missing addon binary {}", binary.display())));
    }
    let inputs = addon_inputs(root, addon, arch_name);
    let stage = root.join("build").join(arch_name);
    let sysroot_lib = root
        .join("build")
        .join(addon)
        .join(arch_name)
        .join("sysroot/usr/lib");
    if let Some(newer) = newer_material_input(&binary, &inputs, &stage, &sysroot_lib) {
        return Ok(Some(format!(
            "stale addon binary {}: {} is newer",
            binary.display(),
            newer.display()
        )));
    }
    let sysroot = sysroot_lib.join("libc.a");
    let libc = stage.join("libc.a");
    if let (Ok(sysroot_meta), Ok(libc_meta)) = (fs::metadata(&sysroot), fs::metadata(&libc))
        && let (Ok(sysroot_time), Ok(libc_time)) = (sysroot_meta.modified(), libc_meta.modified())
        && libc_time > sysroot_time
        && !same_content(&libc, &sysroot)
    {
        return Ok(Some(format!(
            "stale addon sysroot {}: {} is newer",
            sysroot.display(),
            libc.display()
        )));
    }
    Ok(None)
}

/// Build stale or missing add-on binaries, then refuse an image if any are still stale.
pub(crate) fn ensure_current(root: &Path, arch: Arch, profile: &Profile) -> Result<()> {
    let arch_name = arch.as_str();
    let mut pending = std::collections::BTreeSet::new();
    for file in &profile.initfs.files {
        if !file.generated {
            continue;
        }
        let source = file.src.replace("{arch}", arch_name);
        let Some(addon) = addon_of(&source) else {
            continue;
        };
        if !root.join("addons").join(addon).is_dir() {
            continue;
        }
        if stale_addon(root, addon, arch_name, &source)?.is_some() {
            pending.insert(addon.to_string());
        }
    }
    if pending.contains("tls")
        && profile
            .initfs
            .files
            .iter()
            .any(|f| f.src.starts_with("build/ssh/"))
    {
        pending.insert("ssh".to_string());
    }
    if pending.contains("tls") {
        rebuild_addon(root, "tls", arch_name)?;
    }
    for addon in &pending {
        if addon != "tls" {
            rebuild_addon(root, addon, arch_name)?;
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    for file in &profile.initfs.files {
        if !file.generated {
            continue;
        }
        let source = file.src.replace("{arch}", arch_name);
        let Some(addon) = addon_of(&source) else {
            continue;
        };
        if !pending.contains(addon) {
            continue;
        }
        if let Some(reason) = stale_addon(root, addon, arch_name, &source)? {
            bail!(
                "{reason}; rebuild with `sh addons/{}/build.sh --arch {arch_name}` did not produce a current binary",
                addon
            );
        }
    }
    Ok(())
}

pub(crate) fn openrsync(root: &Path, arch: Arch) -> Result<()> {
    let cache = match std::env::var_os("RAVEN_WORLD_TARBALLS") {
        Some(dir) => PathBuf::from(dir),
        None => crate::distribution::world_cache(root)?,
    };
    let arch = arch.as_str();
    let dir = root.join("build/filetransfer");
    let mut cmd = std::process::Command::new("cargo");
    cmd.current_dir(root)
        .args([
            "run",
            "--locked",
            "-q",
            "-p",
            "libc-world",
            "--",
            "build",
            "openrsync",
            "--arch",
            arch,
            "--host-alias",
            "linux",
            "--jobs",
            &std::env::var("CARGO_BUILD_JOBS").unwrap_or_else(|_| "1".into()),
            "--timeout-secs",
            "0",
            "--keep",
            "--tarballs",
        ])
        .arg(cache)
        .arg("--out")
        .arg(dir.join("work"))
        .arg("--results")
        .arg(dir.join("results"));
    println!("==> Building openrsync: {cmd:?}");
    if !cmd.status()?.success() {
        bail!("openrsync failed: {cmd:?}");
    }
    let result: serde_json::Value = serde_json::from_slice(&fs::read(
        dir.join("results").join(arch).join("openrsync.json"),
    )?)?;
    if result["status"] != "built" || result["platform_patches"] != 1 {
        bail!("openrsync missing K600-196 platform patch or unsuccessful: {result}");
    }
    let out = dir.join(arch);
    fs::create_dir_all(&out)?;
    let binary = out.join("openrsync");
    fs::copy(
        dir.join("work").join(arch).join("openrsync/src/openrsync"),
        &binary,
    )?;
    let mut strip = std::process::Command::new("llvm-strip");
    // The GNU build ID hashes discarded debug paths. Retain the Raven ABI note.
    strip
        .args(["--strip-debug", "--remove-section=.note.gnu.build-id"])
        .arg(&binary);
    if !strip.status()?.success() {
        bail!("failed: {strip:?}");
    }
    Ok(())
}

#[cfg(test)]
#[path = "addons_ut.rs"]
mod tests;
