// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the Pi 4 image assembly helpers.

use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use super::*;

fn temporary_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "xtask-pi-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn phdr(bytes: &mut [u8], at: usize, offset: u64, paddr: u64, filesz: u64, memsz: u64) {
    write_u32(bytes, at, 1); // PT_LOAD
    write_u32(bytes, at + 4, 5); // R|X
    write_u64(bytes, at + 8, offset);
    write_u64(bytes, at + 16, paddr);
    write_u64(bytes, at + 24, paddr);
    write_u64(bytes, at + 32, filesz);
    write_u64(bytes, at + 40, memsz);
    write_u64(bytes, at + 48, 0x1000);
}

fn minimal_elf() -> Vec<u8> {
    let mut elf = vec![0u8; 0x3000];
    elf[..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // 64-bit
    elf[5] = 1; // little-endian
    elf[6] = 1; // version
    write_u16(&mut elf, 16, 2); // ET_EXEC
    write_u16(&mut elf, 18, 183); // EM_AARCH64
    write_u32(&mut elf, 20, 1);
    write_u64(&mut elf, 24, PI_LOAD);
    write_u64(&mut elf, 32, 64); // phoff
    write_u32(&mut elf, 48, 0);
    write_u16(&mut elf, 52, 64);
    write_u16(&mut elf, 54, 56);
    write_u16(&mut elf, 56, 2);
    phdr(&mut elf, 64, 0x1000, PI_LOAD, 4, 0x1000);
    phdr(&mut elf, 120, 0x2000, PI_LOAD + 0x1000, 4, 0x1000);
    elf[0x1000..0x1004].copy_from_slice(&[1, 2, 3, 4]);
    elf[0x2000..0x2004].copy_from_slice(&[5, 6, 7, 8]);
    elf
}

fn fake_firmware(dir: &Path) {
    for name in FIRMWARE_FILES {
        fs::write(dir.join(name), format!("firmware:{name}")).expect("firmware file");
    }
    let overlays = dir.join("overlays");
    fs::create_dir_all(&overlays).expect("overlay dir");
    fs::write(overlays.join("disable-bt.dtbo"), b"overlay").expect("overlay file");
    fs::write(overlays.join("overlay_map.dtb"), b"overlay map").expect("overlay map");
}

#[test]
fn pi4_radio_inherits_ufs_with_independent_nic_startup() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let baseline = Profile::load_relaxed(root, "pi4-rootfs").unwrap();
    let mut radio = Profile::load_relaxed(root, "rpi4-0.1-release").unwrap();
    assert!(radio.boot.cmdline.contains("pi4-bt=mini"));
    assert!(!baseline.boot.cmdline.contains("pi4-bt="));
    for service in ["devd", "netd", "resolvd", "getty", "sshd"] {
        let name = format!("/etc/services.d/{service}.toml");
        let file = radio
            .initfs
            .files
            .iter_mut()
            .find(|f| f.path == name)
            .unwrap();
        let config: toml::Value =
            toml::from_str(&fs::read_to_string(root.join(&file.src)).unwrap()).unwrap();
        if service == "devd" {
            assert_eq!(
                config["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .collect::<Vec<_>>(),
                ["devd", "dtb", "launch", "radio-probe", "radio-wifi"]
            );
            assert_eq!(
                config["namespace"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .collect::<Vec<_>>(),
                ["plat", "file"]
            );
            let normal: toml::Value =
                toml::from_str(include_str!("../../profiles/pi4-rootfs.d/devd.manifest")).unwrap();
            let mut probe = config.clone();
            probe["args"].as_array_mut().unwrap().pop();
            probe["args"].as_array_mut().unwrap().pop();
            probe["namespace"]
                .as_array_mut()
                .unwrap()
                .retain(|v| v.as_str() != Some("file"));
            assert_eq!(probe, normal);
        } else if service == "netd" {
            let needs = config["needs"].as_array().unwrap();
            assert!(
                !needs
                    .iter()
                    .any(|key| matches!(key.as_str(), Some("scheme:nic" | "scheme:wlan")))
            );
            for name in ["sys", "nic", "wlan"] {
                assert!(
                    config["namespace_exact"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|key| key.as_str() == Some(name))
                );
            }
            assert!(
                config["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|arg| arg.as_str() == Some("wlan"))
            );
        } else if service == "resolvd" {
            assert_eq!(config["env"]["RESOLVD_IFACE"].as_str(), Some("auto"));
        } else {
            let original = baseline
                .initfs
                .files
                .iter()
                .find(|f| f.path == name)
                .unwrap();
            let normal: toml::Value =
                toml::from_str(&fs::read_to_string(root.join(&original.src)).unwrap()).unwrap();
            let mut login = config.clone();
            assert_eq!(
                login["namespace"]
                    .as_array_mut()
                    .unwrap()
                    .pop()
                    .unwrap()
                    .as_str(),
                Some("wlan"),
                "{service} needs visibility of the late management endpoint"
            );
            assert_eq!(
                login, normal,
                "login grants and dependencies must remain intact"
            );
        }
        file.src = baseline
            .initfs
            .files
            .iter()
            .find(|f| f.path == name)
            .unwrap()
            .src
            .clone();
    }
    for expected in [
        "/usr/libexec/bwfm",
        "/usr/share/licenses/rump-bwfm/NOTICE",
        "/usr/share/licenses/rump-bwfm/manifest.json",
        "/usr/share/licenses/rump-bwfm/licenses/BSD-2-Clause.txt",
        "/usr/share/licenses/rump-bwfm/licenses/BSD-3-Clause.txt",
    ] {
        assert!(
            radio.initfs.files.iter().any(|f| {
                f.path == expected && f.src.starts_with("build/rump-host-aarch64-bwfm-dynamic/")
            }),
            "missing {expected}"
        );
    }
    assert!(
        radio
            .initfs
            .files
            .iter()
            .any(|f| f.path == "/usr/libexec/vcaudio")
    );
    assert!(
        !radio
            .initfs
            .files
            .iter()
            .any(|f| f.path == "/usr/libexec/pwm-audio")
    );
    for file in ["NOTICE", "SOURCE-LICENSES.txt", "manifest.json"] {
        assert!(
            radio
                .initfs
                .files
                .iter()
                .any(|f| f.path == format!("/usr/share/licenses/rump-vcaudio/{file}"))
        );
    }
    radio
        .initfs
        .files
        .retain(|f| !f.src.starts_with("build/rump-host-aarch64-bwfm-dynamic/"));
    assert_eq!(radio.initfs, baseline.initfs);
    assert_eq!(radio.image, baseline.image);
    assert_eq!(
        fs::read(root.join("profiles/rpi4-0.1-release/rootfs.toml")).unwrap(),
        fs::read(root.join("profiles/pi4-rootfs/rootfs.toml")).unwrap()
    );
}

#[test]
fn mini_uart_rejects_unknown_wiring_inputs() {
    for file in [
        "bcm2711-rpi-4-b.dtb",
        "overlays/miniuart-bt.dtbo",
        "overlays/overlay_map.dtb",
    ] {
        assert!(check_radio_wiring(file, b"unexpected dtb").is_err());
    }
}

#[test]
fn pi4_audio_uses_firmware_without_pwm_overlay() {
    let (config, overlays) = boot_config(Some("pi4-audio=vcaudio pi4-bt=mini")).unwrap();
    assert!(config.contains("dtparam=audio=on\n"));
    assert!(!overlays.contains(&"overlays/pwm1.dtbo"));
    assert!(overlays.contains(&"overlays/miniuart-bt.dtbo"));
    assert!(!boot_config(None).unwrap().0.contains("pwm1"));
}

#[test]
fn pi4_bluetooth_keeps_pl011_console() {
    let dir = temporary_dir("bluetooth");
    fake_firmware(&dir);
    fs::write(dir.join("overlays/miniuart-bt.dtbo"), b"radio").unwrap();
    let mut esp = build_esp(&[1, 2, 3], &dir, Some("console=ttyAMA0 pi4-bt=mini")).unwrap();
    assert!(verify_radio_fat(&mut esp).is_err());
    let fat = fatfs::FileSystem::new(Cursor::new(esp), fatfs::FsOptions::new()).unwrap();
    let root = fat.root_dir();
    let mut config = String::new();
    root.open_file("config.txt")
        .unwrap()
        .read_to_string(&mut config)
        .unwrap();
    assert!(config.contains("dtoverlay=miniuart-bt\n"));
    assert!(!config.contains("hdmi.txt"));
    assert!(!config.contains("disable-bt"));
    assert!(config.contains("core_freq=250\n"));
    assert!(config.contains("enable_uart=1\n"));
    assert!(root.open_file("overlays/miniuart-bt.dtbo").is_ok());
    assert!(root.open_file("overlays/disable-bt.dtbo").is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pi4_initfs_limit_accepts_the_parity_image_and_rejects_oversize() {
    let limit = usize::try_from(raven_initfs::MAX_PI4_APPENDED_INITFS).unwrap();
    assert!(ensure_pi4_initfs_size(64 * 1024 * 1024).is_ok());
    assert!(ensure_pi4_initfs_size(66 * 1024 * 1024).is_ok());
    assert!(ensure_pi4_initfs_size(limit).is_ok());
    let error = ensure_pi4_initfs_size(limit + 1).unwrap_err().to_string();
    assert!(error.contains(&limit.to_string()), "{error}");
}

#[test]
fn config_txt_contains_the_contract_and_pi_uart_lines() {
    for line in [
        "arm_64bit=1",
        "kernel=kernel8.img",
        "enable_uart=1",
        "uart_2ndstage=1",
        "dtoverlay=disable-bt",
        "init_uart_clock=48000000",
        "core_freq=250",
        "framebuffer_depth=32",
        "framebuffer_ignore_alpha=1",
        "hdmi_force_hotplug=1",
        "disable_overscan=1",
    ] {
        assert!(
            CONFIG_TXT.lines().any(|item| item == line),
            "missing {line}"
        );
    }
    for line in [
        "framebuffer_width=",
        "framebuffer_height=",
        "hdmi_group=",
        "hdmi_mode=",
    ] {
        assert!(
            !CONFIG_TXT.lines().any(|item| item.starts_with(line)),
            "unexpected fixed HDMI mode line {line}"
        );
    }
}

#[test]
fn required_firmware_and_dtb_are_in_the_list() {
    for name in [
        "bootcode.bin",
        "start4.elf",
        "fixup4.dat",
        "bcm2711-rpi-4-b.dtb",
    ] {
        assert!(FIRMWARE_FILES.contains(&name), "missing {name}");
    }
}

#[test]
fn boot_only_output_is_an_internal_fixture() {
    assert_eq!(
        resolve_output(Path::new("/repo"), None),
        Path::new("/repo/build/aarch64/fixtures/pi4-boot.img")
    );
    assert_eq!(
        resolve_output(Path::new("/repo"), Some(Path::new("/tmp/pi.img"))),
        Path::new("/tmp/pi.img")
    );
}

#[test]
fn flatten_places_segments_at_the_pi_load_address() {
    let flat = flatten_elf(&minimal_elf()).expect("flatten");
    assert_eq!(flat.len(), 0x2000);
    assert_eq!(&flat[..4], &[1, 2, 3, 4]);
    assert_eq!(&flat[0x1000..0x1004], &[5, 6, 7, 8]);
}

#[test]
fn kernel8_appends_the_initfs() {
    let flat = kernel8_image(&minimal_elf(), &[9, 9, 9]).expect("kernel8");
    assert_eq!(flat.len(), 0x2000 + 3);
    assert_eq!(&flat[0x2000..], &[9, 9, 9]);
}

#[test]
fn kernel8_page_aligns_before_appending_the_initfs() {
    let mut elf = minimal_elf();
    phdr(&mut elf, 120, 0x2000, PI_LOAD + 0x1000, 4, 0x1800);
    let flat = kernel8_image(&elf, &[9, 9, 9]).expect("kernel8");
    assert_eq!(flat.len(), 0x3000 + 3);
    assert!(flat[0x2800..0x3000].iter().all(|byte| *byte == 0));
    assert_eq!(&flat[0x3000..], &[9, 9, 9]);
}

#[test]
fn flatten_rejects_a_non_aarch64_elf() {
    let mut elf = minimal_elf();
    write_u16(&mut elf, 18, 62);
    assert!(flatten_elf(&elf).is_err());
}

#[test]
fn flatten_rejects_a_segment_below_the_load_address() {
    let mut elf = minimal_elf();
    phdr(&mut elf, 64, 0x1000, PI_LOAD - 0x1000, 4, 0x1000);
    assert!(flatten_elf(&elf).is_err());
}

#[test]
fn flatten_rejects_overlapping_segments() {
    let mut elf = minimal_elf();
    phdr(&mut elf, 120, 0x2000, PI_LOAD, 4, 0x1000);
    assert!(flatten_elf(&elf).is_err());
}

#[test]
fn boot_partition_contains_the_required_files() {
    let dir = temporary_dir("fat");
    let firmware = dir.join("firmware");
    fs::create_dir_all(&firmware).expect("firmware dir");
    fake_firmware(&firmware);
    let kernel8 = kernel8_image(&minimal_elf(), &[1, 2, 3]).expect("kernel8");
    let esp = build_esp(&kernel8, &firmware, Some("console=ttyAMA0 loglevel=info")).expect("esp");
    let fs = fatfs::FileSystem::new(Cursor::new(esp.clone()), fatfs::FsOptions::new())
        .expect("fat filesystem");
    let root = fs.root_dir();
    assert!(root.open_file("hdmi.txt").is_err());
    assert!(!CONFIG_TXT.contains("include hdmi.txt"));
    let mut names: Vec<String> = root
        .iter()
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    names.sort();
    for name in [
        "LICENCE.broadcom",
        "bcm2711-rpi-4-b.dtb",
        "bootcode.bin",
        "cmdline.txt",
        "config.txt",
        "fixup4.dat",
        "kernel8.img",
        "start4.elf",
    ] {
        assert!(
            names.contains(&name.to_string()),
            "missing {name} in {names:?}"
        );
    }
    let overlays = root.open_dir("overlays").expect("overlays");
    let overlay_names: Vec<String> = overlays
        .iter()
        .map(|entry| entry.expect("overlay entry").file_name())
        .collect();
    for name in ["disable-bt.dtbo", "overlay_map.dtb"] {
        assert!(
            overlay_names.contains(&name.to_string()),
            "missing overlay {name} in {overlay_names:?}"
        );
    }
    let again =
        build_esp(&kernel8, &firmware, Some("console=ttyAMA0 loglevel=info")).expect("esp again");
    assert_eq!(esp, again, "the FAT boot partition is not deterministic");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boot_partition_carries_the_kernel_command_line() {
    let dir = temporary_dir("cmdline");
    let firmware = dir.join("firmware");
    fs::create_dir_all(&firmware).expect("firmware dir");
    fake_firmware(&firmware);
    let kernel8 = kernel8_image(&minimal_elf(), &[1, 2, 3]).expect("kernel8");
    let esp = build_esp(&kernel8, &firmware, Some("console=ttyAMA0 loglevel=info")).expect("esp");
    let fs =
        fatfs::FileSystem::new(Cursor::new(esp), fatfs::FsOptions::new()).expect("fat filesystem");
    let mut text = String::new();
    fs.root_dir()
        .open_file("cmdline.txt")
        .expect("cmdline.txt is missing from the Pi boot partition")
        .read_to_string(&mut text)
        .expect("read cmdline.txt");
    assert_eq!(text, "console=ttyAMA0 loglevel=info\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn firmware_fixture_may_omit_cmdline() {
    let dir = temporary_dir("cmdline-sd");
    let firmware = dir.join("firmware");
    fs::create_dir_all(&firmware).expect("firmware dir");
    fake_firmware(&firmware);
    let kernel8 = kernel8_image(&minimal_elf(), &[1, 2, 3]).expect("kernel8");
    let esp = build_esp(&kernel8, &firmware, None).expect("esp");
    let fs =
        fatfs::FileSystem::new(Cursor::new(esp), fatfs::FsOptions::new()).expect("fat filesystem");
    assert!(fs.root_dir().open_file("cmdline.txt").is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boot_cmdline_uses_the_profile_and_honours_the_override() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root");
    let profile = Profile::load(root, "pi4-release").expect("pi4-release profile");
    assert_eq!(
        boot_cmdline(&profile, None),
        "console=ttyAMA0 loglevel=info"
    );
    assert_eq!(
        boot_cmdline(&profile, Some("console=ttyS0 test-exit=1")),
        "console=ttyS0 test-exit=1"
    );
}

#[test]
fn missing_firmware_is_a_clear_error() {
    let dir = temporary_dir("missing");
    let firmware = dir.join("firmware");
    fs::create_dir_all(&firmware).expect("firmware dir");
    fake_firmware(&firmware);
    fs::remove_file(firmware.join("start4.elf")).expect("remove");
    let error = build_esp(&[1, 2, 3], &firmware, None).expect_err("missing firmware");
    assert!(error.to_string().contains("start4.elf"), "{error}");
    let _ = fs::remove_dir_all(&dir);
}
