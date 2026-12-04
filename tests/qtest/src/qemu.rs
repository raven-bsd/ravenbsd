// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Firmware discovery and QEMU/image command construction (pure functions).

use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const OVMF_CODE: &str = "/usr/share/OVMF/OVMF_CODE_4M.fd";
const OVMF_VARS: &str = "/usr/share/OVMF/OVMF_VARS_4M.fd";
const AAVMF_CODE: &str = "/usr/share/AAVMF/AAVMF_CODE.fd";
const AAVMF_VARS: &str = "/usr/share/AAVMF/AAVMF_VARS.fd";

/// Environment variable selecting the guest CPU count (`-smp`).
const SMP_ENV: &str = "RAVEN_QT_SMP";
/// Largest guest CPU count the q35/virt machines accept; QEMU's own limit is higher.
const SMP_MAX: u32 = 255;

/// Paired pflash images for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Firmware {
    pub code: PathBuf,
    pub vars: PathBuf,
}

/// A program and its argument vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QemuCommand {
    pub program: String,
    pub args: Vec<String>,
}

/// Find firmware paths: CLI first, then environment, then the x86-64 defaults.
pub(crate) fn resolve_firmware(
    arch: &str,
    cli_code: Option<&Path>,
    cli_vars: Option<&Path>,
) -> Result<Firmware, String> {
    let (env_code_name, env_vars_name) = match arch {
        "aarch64" => ("RAVEN_AAVMF_CODE", "RAVEN_AAVMF_VARS"),
        _ => ("RAVEN_OVMF_CODE", "RAVEN_OVMF_VARS"),
    };
    let env_code = env::var_os(env_code_name).map(PathBuf::from);
    let env_vars = env::var_os(env_vars_name).map(PathBuf::from);
    select_firmware(
        arch,
        cli_code,
        cli_vars,
        env_code.as_deref(),
        env_vars.as_deref(),
    )
}

/// Default pflash images for an architecture, when the CLI and environment are silent.
pub(crate) fn default_firmware(arch: &str) -> Option<(&'static str, &'static str)> {
    match arch {
        "x86_64" => Some((OVMF_CODE, OVMF_VARS)),
        "aarch64" => Some((AAVMF_CODE, AAVMF_VARS)),
        _ => None,
    }
}

/// Pure firmware selection, separated from the environment for tests.
pub(crate) fn select_firmware(
    arch: &str,
    cli_code: Option<&Path>,
    cli_vars: Option<&Path>,
    env_code: Option<&Path>,
    env_vars: Option<&Path>,
) -> Result<Firmware, String> {
    let (default_code, default_vars) = default_firmware(arch)
        .ok_or_else(|| format!("no firmware discovery rule for arch `{arch}`"))?;
    let (code, vars) = (
        cli_code
            .or(env_code)
            .map_or_else(|| PathBuf::from(default_code), Path::to_path_buf),
        cli_vars
            .or(env_vars)
            .map_or_else(|| PathBuf::from(default_vars), Path::to_path_buf),
    );
    if !code.is_file() {
        return Err(format!("firmware code not found: {}", code.display()));
    }
    if !vars.is_file() {
        return Err(format!("firmware vars not found: {}", vars.display()));
    }
    Ok(Firmware { code, vars })
}

/// QEMU program name for an architecture.
pub(crate) fn program_for(arch: &str) -> Result<String, String> {
    match arch {
        "x86_64" => Ok("qemu-system-x86_64".to_string()),
        "aarch64" => Ok("qemu-system-aarch64".to_string()),
        "riscv64" => Ok("qemu-system-riscv64".to_string()),
        other => Err(format!("unknown architecture `{other}`")),
    }
}

/// Build the fixed QEMU arguments from `architecture/02` section 6 plus the case extras.
fn image_drive(image: &Path, disk_if: Option<&str>, disk_format: Option<&str>) -> String {
    let format = disk_format.unwrap_or("raw");
    match disk_if {
        Some(interface) => format!("if={interface},format={format},file={}", image.display()),
        None => format!("format={format},file={}", image.display()),
    }
}

pub(crate) fn qemu_command(
    arch: &str,
    image: &Path,
    firmware: &Firmware,
    extra: &[String],
    disk_if: Option<&str>,
    disk_format: Option<&str>,
) -> Result<QemuCommand, String> {
    qemu_command_with_smp(
        arch,
        image,
        firmware,
        extra,
        disk_if,
        disk_format,
        smp_override()?,
    )
}

/// Parse `RAVEN_QT_SMP`: unset keeps the case default, a parsed count overrides it.
///
/// An empty or unparsable value is a configuration error, not a silent fallback to the default.
fn parse_smp(value: Option<&OsStr>) -> Result<Option<u32>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let text = value
        .to_str()
        .ok_or_else(|| format!("{SMP_ENV} is not valid UTF-8"))?;
    let count: u32 = text
        .trim()
        .parse()
        .map_err(|_| format!("{SMP_ENV} must be a CPU count, got `{text}`"))?;
    if count == 0 || count > SMP_MAX {
        return Err(format!("{SMP_ENV} must be 1..={SMP_MAX}, got `{text}`"));
    }
    Ok(Some(count))
}

/// Read the CPU-count override from the environment.
fn smp_override() -> Result<Option<u32>, String> {
    parse_smp(env::var_os(SMP_ENV).as_deref())
}

/// Build the QEMU arguments with an explicit CPU-count override.
///
/// `None` keeps the contract defaults: `-smp 4` on x86-64 and QEMU's single vCPU on aarch64. A
/// count replaces the x86-64 default and adds the aarch64 `-smp` the matrix rows select.
fn qemu_command_with_smp(
    arch: &str,
    image: &Path,
    firmware: &Firmware,
    extra: &[String],
    disk_if: Option<&str>,
    disk_format: Option<&str>,
    smp: Option<u32>,
) -> Result<QemuCommand, String> {
    let program = program_for(arch)?;
    let mut args: Vec<String> = Vec::new();
    match arch {
        "x86_64" => {
            for argument in ["-machine", "q35", "-m", "512M"] {
                args.push(argument.to_string());
            }
            args.push("-smp".to_string());
            args.push(smp.map_or_else(|| "4".to_string(), |count| count.to_string()));
            for argument in [
                "-serial",
                "stdio",
                "-display",
                "none",
                "-monitor",
                "none",
                "-no-reboot",
            ] {
                args.push(argument.to_string());
            }
            args.push("-drive".to_string());
            args.push(format!(
                "if=pflash,format=raw,readonly=on,file={}",
                firmware.code.display()
            ));
            args.push("-drive".to_string());
            args.push(format!(
                "if=pflash,format=raw,file={}",
                firmware.vars.display()
            ));
            args.push("-drive".to_string());
            args.push(image_drive(image, disk_if, disk_format));
            args.push("-device".to_string());
            args.push("isa-debug-exit,iobase=0xf4,iosize=0x04".to_string());
        }
        "aarch64" => {
            // GICv2 matches the Pi 4 GIC-400 this driver targets; the default `virt` GICv3
            // would exercise a different device.
            for argument in [
                "-M",
                "virt,gic-version=2",
                "-cpu",
                "cortex-a72",
                "-m",
                "512M",
                "-nographic",
                "-semihosting-config",
                "enable=on,target=native",
            ] {
                args.push(argument.to_string());
            }
            if let Some(count) = smp {
                args.push("-smp".to_string());
                args.push(count.to_string());
            }
            args.push("-drive".to_string());
            args.push(format!(
                "if=pflash,format=raw,readonly=on,file={}",
                firmware.code.display()
            ));
            args.push("-drive".to_string());
            args.push(format!(
                "if=pflash,format=raw,file={}",
                firmware.vars.display()
            ));
            args.push("-drive".to_string());
            args.push(image_drive(image, disk_if, disk_format));
        }
        other => return Err(format!("no QEMU command line for arch `{other}`")),
    }
    args.extend(extra.iter().cloned());
    Ok(QemuCommand { program, args })
}

/// Command that asks xtask (K05) to build a per-case image.
pub(crate) fn image_command(
    arch: &str,
    profile: &str,
    boot_cmdline: Option<&str>,
    initfs: Option<&Path>,
    kernel: Option<&Path>,
    output: &Path,
) -> (String, Vec<String>) {
    let mut args = vec![
        "xtask".to_string(),
        "image".to_string(),
        "--arch".to_string(),
        arch.to_string(),
        "--profile".to_string(),
        profile.to_string(),
    ];
    if let Some(cmdline) = boot_cmdline {
        args.push("--cmdline".to_string());
        args.push(cmdline.to_string());
    }
    if let Some(initfs) = initfs {
        args.push("--initfs".to_string());
        args.push(initfs.display().to_string());
    }
    if let Some(kernel) = kernel {
        args.push("--kernel".to_string());
        args.push(kernel.display().to_string());
    }
    args.push("--output".to_string());
    args.push(output.display().to_string());
    ("cargo".to_string(), args)
}

/// Whether a program is present in `PATH`.
pub(crate) fn command_exists(name: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|directory| directory.join(name).is_file())
}

#[cfg(test)]
#[path = "qemu_ut.rs"]
mod tests;
