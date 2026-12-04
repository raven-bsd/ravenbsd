// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the QEMU command construction and firmware selection.

use super::*;
use crate::testutil::TempDir;

fn firmware(temp: &TempDir) -> Firmware {
    let code = temp.path().join("CODE.fd");
    let vars = temp.path().join("VARS.fd");
    std::fs::write(&code, b"code").unwrap();
    std::fs::write(&vars, b"vars").unwrap();
    Firmware { code, vars }
}

fn command(arch: &str, firmware: &Firmware, smp: Option<u32>) -> QemuCommand {
    qemu_command_with_smp(
        arch,
        Path::new("build/qtest/case.img"),
        firmware,
        &[],
        None,
        None,
        smp,
    )
    .unwrap()
}

/// The `-smp` value of a command line, if the pair is present exactly once.
fn smp_value(args: &[String]) -> Option<&str> {
    let mut positions = args
        .iter()
        .enumerate()
        .filter(|(_, argument)| argument.as_str() == "-smp");
    let (index, _) = positions.next()?;
    assert!(positions.next().is_none(), "-smp appears more than once");
    args.get(index + 1).map(String::as_str)
}

#[test]
fn x86_command_matches_the_contract() {
    let temp = TempDir::new("qemu-x86");
    let firmware = firmware(&temp);
    let command = command("x86_64", &firmware, None);
    assert_eq!(command.program, "qemu-system-x86_64");
    assert_eq!(
        command.args,
        vec![
            "-machine",
            "q35",
            "-m",
            "512M",
            "-smp",
            "4",
            "-serial",
            "stdio",
            "-display",
            "none",
            "-monitor",
            "none",
            "-no-reboot",
            "-drive",
            "if=pflash,format=raw,readonly=on,file=<CODE>",
            "-drive",
            "if=pflash,format=raw,file=<VARS>",
            "-drive",
            "format=raw,file=build/qtest/case.img",
            "-device",
            "isa-debug-exit,iobase=0xf4,iosize=0x04",
        ]
        .into_iter()
        .map(|value| {
            value
                .replace("<CODE>", &firmware.code.display().to_string())
                .replace("<VARS>", &firmware.vars.display().to_string())
        })
        .collect::<Vec<_>>()
    );
}

#[test]
fn x86_smp_override_replaces_the_default() {
    let temp = TempDir::new("qemu-x86-smp");
    let firmware = firmware(&temp);
    for count in [1u32, 2, 4] {
        let command = command("x86_64", &firmware, Some(count));
        let expected = count.to_string();
        assert_eq!(smp_value(&command.args), Some(expected.as_str()));
    }
}

#[test]
fn a_case_image_can_be_a_virtio_qcow2() {
    let temp = TempDir::new("qemu-virtio");
    let firmware = firmware(&temp);
    let command = qemu_command(
        "x86_64",
        Path::new("build/qtest/case.qcow2"),
        &firmware,
        &[],
        Some("virtio"),
        Some("qcow2"),
    )
    .unwrap();
    assert!(
        command
            .args
            .iter()
            .any(|arg| { arg == "if=virtio,format=qcow2,file=build/qtest/case.qcow2" })
    );
}

#[test]
fn aarch64_command_matches_the_contract() {
    let temp = TempDir::new("qemu-arm");
    let firmware = firmware(&temp);
    let command = command("aarch64", &firmware, None);
    assert_eq!(command.program, "qemu-system-aarch64");
    assert_eq!(
        command.args,
        vec![
            "-M",
            "virt,gic-version=2",
            "-cpu",
            "cortex-a72",
            "-m",
            "512M",
            "-nographic",
            "-semihosting-config",
            "enable=on,target=native",
            "-drive",
            "if=pflash,format=raw,readonly=on,file=<CODE>",
            "-drive",
            "if=pflash,format=raw,file=<VARS>",
            "-drive",
            "format=raw,file=build/qtest/case.img",
        ]
        .into_iter()
        .map(|value| {
            value
                .replace("<CODE>", &firmware.code.display().to_string())
                .replace("<VARS>", &firmware.vars.display().to_string())
        })
        .collect::<Vec<_>>()
    );
}

#[test]
fn aarch64_smp_override_adds_one_pair() {
    let temp = TempDir::new("qemu-arm-smp");
    let firmware = firmware(&temp);
    for count in [1u32, 2, 4] {
        let command = command("aarch64", &firmware, Some(count));
        let expected = count.to_string();
        assert_eq!(smp_value(&command.args), Some(expected.as_str()));
    }
}

#[test]
fn smp_override_keeps_the_default_when_unset() {
    assert_eq!(parse_smp(None), Ok(None));
    assert_eq!(parse_smp(Some(OsStr::new("1"))), Ok(Some(1)));
    assert_eq!(parse_smp(Some(OsStr::new("2"))), Ok(Some(2)));
    assert_eq!(parse_smp(Some(OsStr::new("4"))), Ok(Some(4)));
    assert_eq!(parse_smp(Some(OsStr::new(" 4 "))), Ok(Some(4)));
}

#[test]
fn smp_override_rejects_bad_values() {
    for value in ["", "0", "256", "four", "-1"] {
        let error = parse_smp(Some(OsStr::new(value))).unwrap_err();
        assert!(error.contains(SMP_ENV), "{value}: {error}");
    }
}

#[test]
fn qemu_extra_is_appended_last() {
    let temp = TempDir::new("qemu-extra");
    let firmware = firmware(&temp);
    let extra = vec!["-d".to_string(), "guest_errors".to_string()];
    let command = qemu_command(
        "x86_64",
        Path::new("build/qtest/case.img"),
        &firmware,
        &extra,
        None,
        None,
    )
    .unwrap();
    assert_eq!(&command.args[command.args.len() - 2..], extra.as_slice());
}

#[test]
fn cli_firmware_wins_over_environment() {
    let temp = TempDir::new("firmware-cli");
    let cli_code = temp.path().join("cli-code.fd");
    let cli_vars = temp.path().join("cli-vars.fd");
    let env_code = temp.path().join("env-code.fd");
    let env_vars = temp.path().join("env-vars.fd");
    for path in [&cli_code, &cli_vars, &env_code, &env_vars] {
        std::fs::write(path, b"x").unwrap();
    }
    let selected = select_firmware(
        "x86_64",
        Some(&cli_code),
        Some(&cli_vars),
        Some(&env_code),
        Some(&env_vars),
    )
    .unwrap();
    assert_eq!(selected.code, cli_code);
    assert_eq!(selected.vars, cli_vars);
}

#[test]
fn environment_wins_over_x86_defaults() {
    let temp = TempDir::new("firmware-env");
    let env_code = temp.path().join("env-code.fd");
    let env_vars = temp.path().join("env-vars.fd");
    std::fs::write(&env_code, b"x").unwrap();
    std::fs::write(&env_vars, b"x").unwrap();
    let selected = select_firmware("x86_64", None, None, Some(&env_code), Some(&env_vars)).unwrap();
    assert_eq!(selected.code, env_code);
    assert_eq!(selected.vars, env_vars);
}

#[test]
fn missing_firmware_is_a_reason() {
    let error = select_firmware(
        "x86_64",
        Some(Path::new("/no/such/code.fd")),
        Some(Path::new("/no/such/vars.fd")),
        None,
        None,
    )
    .unwrap_err();
    assert!(error.contains("firmware code not found"), "{error}");
}

#[test]
fn aarch64_missing_firmware_is_a_reason() {
    let error = select_firmware(
        "aarch64",
        Some(Path::new("/no/such/code.fd")),
        Some(Path::new("/no/such/vars.fd")),
        None,
        None,
    )
    .unwrap_err();
    assert!(error.contains("firmware code not found"), "{error}");
}

#[test]
fn aarch64_defaults_are_aavmf() {
    let (code, vars) = default_firmware("aarch64").unwrap();
    assert_eq!(code, "/usr/share/AAVMF/AAVMF_CODE.fd");
    assert_eq!(vars, "/usr/share/AAVMF/AAVMF_VARS.fd");
    let (code, vars) = default_firmware("x86_64").unwrap();
    assert_eq!(code, OVMF_CODE);
    assert_eq!(vars, OVMF_VARS);
}

#[test]
fn unsupported_arch_has_a_reason() {
    let error = select_firmware("sparc64", None, None, None, None).unwrap_err();
    assert!(error.contains("sparc64"), "{error}");
}

#[test]
fn image_command_matches_the_contract() {
    let (program, args) = image_command(
        "x86_64",
        "base",
        Some("console=ttyS0 test-exit=1"),
        None,
        None,
        Path::new("build/qtest/boot.img"),
    );
    assert_eq!(program, "cargo");
    assert_eq!(
        args,
        vec![
            "xtask",
            "image",
            "--arch",
            "x86_64",
            "--profile",
            "base",
            "--cmdline",
            "console=ttyS0 test-exit=1",
            "--output",
            "build/qtest/boot.img",
        ]
    );
}

#[test]
fn image_command_without_cmdline() {
    let (_, args) = image_command("aarch64", "base", None, None, None, Path::new("out.img"));
    assert!(!args.contains(&"--cmdline".to_string()));
    assert_eq!(args[args.len() - 2], "--output");
}

#[test]
fn image_command_forwards_initfs_and_kernel_overrides() {
    let (_, args) = image_command(
        "x86_64",
        "base",
        None,
        Some(Path::new("build/fixtures/s24-spawn/initfs.img")),
        Some(Path::new("build/fixtures/testkernel/kernel.elf")),
        Path::new("build/qtest/case.img"),
    );
    let initfs = args.iter().position(|arg| arg == "--initfs").unwrap();
    assert_eq!(args[initfs + 1], "build/fixtures/s24-spawn/initfs.img");
    let kernel = args.iter().position(|arg| arg == "--kernel").unwrap();
    assert_eq!(args[kernel + 1], "build/fixtures/testkernel/kernel.elf");
    assert_eq!(args[args.len() - 2], "--output");
    assert!(initfs < kernel, "options follow the case file order");
}

#[test]
fn program_names_are_arch_specific() {
    assert_eq!(program_for("x86_64").unwrap(), "qemu-system-x86_64");
    assert_eq!(program_for("aarch64").unwrap(), "qemu-system-aarch64");
    assert_eq!(program_for("riscv64").unwrap(), "qemu-system-riscv64");
    assert!(program_for("mips").is_err());
}
