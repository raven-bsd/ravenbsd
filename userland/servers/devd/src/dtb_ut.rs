// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the device-tree platform-bus parser.

use crate::dtb::*;

use raven_fdt_lite::{DmaWindow, FdtError};
use raven_proto_dev::parse_drivers;

const FIXTURE_HEX: &str = include_str!("../../../../tests/fixtures/pi4-devd/pi4-devd.dtb.hex");
const BAD_RANGES_HEX: &str =
    include_str!("../../../../tests/fixtures/pi4-devd/pi4-devd-bad-ranges.dtb.hex");

fn decode_hex(text: &str) -> Vec<u8> {
    let mut digits = String::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.is_empty() && !line.starts_with('#') {
            digits.push_str(line);
        }
    }
    digits
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn device<'a>(devices: &'a [DeviceSpec], path: &str) -> &'a DeviceSpec {
    devices
        .iter()
        .find(|device| device.path == path)
        .unwrap_or_else(|| panic!("missing device {path}"))
}

#[test]
fn archived_tree_cannot_confirm_radio_wiring() {
    let fixture = decode_hex(FIXTURE_HEX);
    assert_eq!(pi4_radio_wiring(&fixture).sources, (false, false));
}

#[test]
#[ignore = "set PI4_APPLIED_DTB to a Pi 4 B tree with miniuart-bt applied"]
fn radio_board_cannot_be_a_fallback_compatible() {
    let mut blob = std::fs::read(std::env::var_os("PI4_APPLIED_DTB").unwrap()).unwrap();
    let root = raven_fdt_lite::Fdt::parse(&blob).unwrap().root().unwrap();
    let compat = root.property("compatible").unwrap();
    let offset = compat.as_ptr() as usize - blob.as_ptr() as usize;
    let end = offset + compat.len();
    let primary = root.property_str("compatible").unwrap().len() + 1;
    blob[offset..end].rotate_left(primary);
    let wiring = pi4_radio_wiring(&blob);
    assert_eq!(wiring.sources, (false, false));
    assert_eq!(wiring.board, None);
}

#[test]
fn platform_plan_follows_the_phy_handle_even_for_a_different_driver_binary() {
    let mut blob = decode_hex(FIXTURE_HEX);
    let mac_path = "/scb/ethernet@7d580000";
    let launch = |blob: &[u8], args: &[String]| {
        let devices = parse(blob).unwrap();
        crate::platform::plan(device(&devices, mac_path), args).map(|p| p.tokens())
    };
    let tokens = launch(&blob, &[]).unwrap();
    assert!(tokens.contains(&"phy=5".to_string()));
    assert!(tokens.contains(&"phy_mode=rgmii-txid".to_string()));
    for arg in ["phy=1", "phy_mode=rgmii-rxid"] {
        assert!(launch(&blob, &[arg.to_string()]).is_err());
    }
    let mac = raven_fdt_lite::Fdt::parse(&blob)
        .unwrap()
        .find_node(mac_path)
        .unwrap();
    let mdio = mac.children().next().unwrap();
    let mut invalid = Vec::new();
    for (node, key, value) in [
        (mac, "phy-handle", 1u32),
        (mdio, "reg", 0x20000),
        (mdio.children().next().unwrap(), "phandle", 3),
        (mdio.children().nth(1).unwrap(), "reg", 32),
    ] {
        let offset = node.property(key).unwrap().as_ptr() as usize - blob.as_ptr() as usize;
        invalid.push((offset, value));
    }
    for (offset, value) in invalid {
        let original = blob[offset..offset + 4].to_vec();
        blob[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        assert!(launch(&blob, &[]).is_err(), "accepted {value} at {offset}");
        let devices = parse(&blob).unwrap();
        assert!(crate::platform::plan(device(&devices, "/emmc2bus/mmc@7e340000"), &[]).is_ok());
        blob[offset..offset + 4].copy_from_slice(&original);
    }
}

#[test]
fn genet_only_fixture_has_no_interrupt_controller() {
    let blob = decode_hex(include_str!(
        "../../../../tests/fixtures/pi4-genet/pi4-genet-valid.dtb.hex"
    ));
    assert_eq!(parse(&blob), Err(DtbError::MissingInterruptParent));
}

#[test]
#[ignore = "set PI4_APPLIED_DTB to a firmware-applied Pi 4 B tree"]
fn genet_arguments_follow_the_matched_mdio_child_and_mac_mode() {
    let mut blob = std::fs::read(std::env::var_os("PI4_APPLIED_DTB").unwrap()).unwrap();
    let path = "/scb/ethernet@7d580000";
    let fdt = raven_fdt_lite::Fdt::parse(&blob).unwrap();
    let mac = fdt.find_node(path).unwrap();
    let phy = fdt
        .find_node("/scb/ethernet@7d580000/mdio@e14/ethernet-phy@1")
        .unwrap();
    let offset = |v: &[u8]| v.as_ptr() as usize - blob.as_ptr() as usize;
    let reg = offset(phy.property("reg").unwrap());
    let mode = offset(mac.property("phy-mode").unwrap());
    let handle = offset(mac.property("phy-handle").unwrap());
    let launch = |blob: &[u8], args: &[String]| {
        let devices = parse(blob).unwrap();
        crate::platform::plan(device(&devices, path), args).map(|p| p.tokens())
    };
    for (id, name) in [(1u32, "rgmii-rxid"), (5, "rgmii-txid")] {
        blob[reg..reg + 4].copy_from_slice(&id.to_be_bytes());
        blob[mode..mode + name.len()].copy_from_slice(name.as_bytes());
        let tokens = launch(&blob, &[]).unwrap();
        assert!(tokens.contains(&alloc::format!("phy={id}")));
        assert!(tokens.contains(&alloc::format!("phy_mode={name}")));
    }
    for arg in ["phy=1", "phy_mode=rgmii-rxid"] {
        assert!(launch(&blob, &[arg.to_string()]).is_err());
    }
    blob[handle..handle + 4].fill(0);
    assert!(launch(&blob, &[]).is_err());
}

#[test]
#[ignore = "set PI4_APPLIED_DTB to a Pi 4 B tree with miniuart-bt applied"]
fn bluetooth_aux_grant_requires_disabled_sharing_spi() {
    let mut blob = std::fs::read(std::env::var_os("PI4_APPLIED_DTB").unwrap()).unwrap();
    let wiring = pi4_radio_wiring(&blob).aux.unwrap();
    assert_eq!(wiring.mmio.base, 0xfe21_5000);
    assert_eq!(wiring.mmio.size, 128);
    assert_eq!(wiring.irq.intid(), 125);
    assert_eq!(wiring.shutdown.flags(), 0);
    for path in ["/soc/spi@7e215080", "/soc/spi@7e2150c0"] {
        let prop = raven_fdt_lite::Fdt::parse(&blob)
            .unwrap()
            .find_node(path)
            .unwrap()
            .property("status")
            .unwrap();
        let start = prop.as_ptr() as usize - blob.as_ptr() as usize;
        blob[start..start + 9].copy_from_slice(b"reserved\0");
        let rejected = pi4_radio_wiring(&blob);
        assert!(rejected.aux.is_none());
        assert!(rejected.sources.0);
        blob[start..start + 9].copy_from_slice(b"disabled\0");
    }
}

#[test]
#[ignore = "set PI4_APPLIED_DTB to a Pi 4 B tree with miniuart-bt applied"]
fn bluetooth_shutdown_reaches_only_the_verified_platform_plan() {
    let mut blob = std::fs::read(std::env::var_os("PI4_APPLIED_DTB").unwrap()).unwrap();
    let fdt = raven_fdt_lite::Fdt::parse(&blob).unwrap();
    let bt = fdt.find_node("/soc/serial@7e215040/bluetooth").unwrap();
    let gpio = fdt.find_node("/soc/firmware/gpio").unwrap();
    let offset = |property: &[u8]| property.as_ptr() as usize - blob.as_ptr() as usize;
    let spec = offset(bt.property("shutdown-gpios").unwrap());
    let names = offset(gpio.property("gpio-line-names").unwrap());
    let cells = offset(gpio.property("#gpio-cells").unwrap());
    let devices = with_pi4_platform(parse(&blob).unwrap());
    let base = crate::platform::plan(
        device(&devices, "/platd"),
        &[
            "bar=0",
            "bar=1",
            "resources=dma",
            "dma_size=256",
            "mailbox=3:64",
            "gpio=4:180",
            "dma=5:256",
        ]
        .map(String::from),
    )
    .unwrap();
    let inspect = |blob: &[u8], opt_in| {
        let radio = pi4_radio_wiring(blob);
        let mut plan = base.clone();
        plan.radio_pins(opt_in && radio.sources.0, radio.aux.filter(|_| opt_in));
        assert_eq!(plan.grants(), base.grants());
        plan.rest
            .into_iter()
            .find(|arg| arg.starts_with("bt-shutdown="))
    };
    assert_eq!(inspect(&blob, true).as_deref(), Some("bt-shutdown=0:0"));
    assert_eq!(inspect(&blob, false), None);
    blob[spec + 11] = 1;
    assert_eq!(inspect(&blob, true).as_deref(), Some("bt-shutdown=0:1"));
    // The alternate wiring belongs to the test tree; keep WL_ON at its own line.
    blob[names..names + 18].copy_from_slice(b"UNUSE\0WL_ON\0BT_ON\0");
    blob[spec + 7] = 2;
    assert_eq!(inspect(&blob, true).as_deref(), Some("bt-shutdown=2:1"));
    for (index, bad) in [
        (spec + 3, 0),
        (spec + 7, 1),
        (spec + 7, 8),
        (spec + 11, 2),
        (cells + 3, 1),
    ] {
        let old = blob[index];
        blob[index] = bad;
        assert_eq!(inspect(&blob, true), None);
        blob[index] = old;
    }
}

#[test]
#[ignore = "set PI4_APPLIED_DTB to a Pi 4 B tree with miniuart-bt applied"]
fn pi4_sdio_preserves_emmc2_irq_and_uart_aliases() {
    let blob = std::fs::read(std::env::var_os("PI4_APPLIED_DTB").unwrap()).unwrap();
    let wiring = pi4_radio_wiring(&blob);
    assert_eq!(wiring.sources, (true, true));
    assert_eq!(wiring.board, Some("raspberrypi,4-model-b"));
    let devices = parse(&blob).unwrap();
    let ethernet = device(&devices, "/scb/ethernet@7d580000");
    let launch = crate::platform::plan(ethernet, &[]).unwrap().tokens();
    assert!(launch.contains(&"phy=1".to_string()));
    assert!(launch.contains(&"phy_mode=rgmii-rxid".to_string()));
    for path in ["/soc/mmcnr@7e300000", "/emmc2bus/mmc@7e340000"] {
        assert_eq!(device(&devices, path).interrupts[0].intid(), 158);
    }
    assert!(
        !devices
            .iter()
            .any(|d| d.path.ends_with("/wifi@1") || d.path == "/soc/mmc@7e300000")
    );
    for (path, property, expected) in [
        ("/aliases", "bluetooth", (true, false)),
        (
            "/soc/serial@7e215040/bluetooth",
            "shutdown-gpios",
            (true, false),
        ),
        ("/soc/firmware/gpio", "gpio-line-names", (false, false)),
        ("/soc/mmcnr@7e300000", "clocks", (false, true)),
        (
            "/soc/gpio@7e200000/uart1_bt_pins",
            "brcm,pull",
            (true, false),
        ),
        ("/soc/gpio@7e200000/sdio_pins", "brcm,pull", (false, true)),
        (
            "/soc/gpio@7e200000/uart1_bt_pins",
            "brcm,pins",
            (true, false),
        ),
        ("/soc/mmcnr@7e300000", "interrupts", (false, true)),
        ("/emmc2bus/mmc@7e340000", "interrupts", (false, true)),
        ("/soc/mmcnr@7e300000/wifi@1", "reg", (false, true)),
        (
            "/soc/gpio@7e200000/sdio_pins",
            "brcm,function",
            (false, true),
        ),
    ] {
        let mut bad = blob.clone();
        let node = raven_fdt_lite::Fdt::parse(&blob)
            .unwrap()
            .find_node(path)
            .unwrap();
        let bytes = node.property(property).unwrap();
        let offset = bytes.as_ptr() as usize - blob.as_ptr() as usize;
        if property == "bluetooth" {
            bad[offset..offset + bytes.len()].copy_from_slice(b"/soc/serial@7e201000/bluetooth\0");
        } else {
            bad[offset + 3] ^= 1;
        }
        assert_eq!(
            pi4_radio_wiring(&bad).sources,
            expected,
            "{path} {property}"
        );
    }
}

#[test]
fn fixture_lists_genet_emmc2_pwm1_and_rng200() {
    let fixture = decode_hex(FIXTURE_HEX);
    let devices = parse(&fixture).unwrap();
    assert_eq!(
        devices.len(),
        5,
        "four peripherals plus the GIC interrupt controller"
    );

    let genet = device(&devices, "/scb/ethernet@7d580000");
    assert_eq!(genet.compatible(), Some("brcm,bcm2711-genet-v5"));
    assert_eq!(
        genet.regs,
        [RegWindow {
            base: 0xfd58_0000,
            size: 0x1_0000
        }]
    );
    assert_eq!(genet.irq_label(), "spi=157,spi=158");
    assert!(genet.dma.is_empty(), "scb declares no dma-ranges");

    let emmc2 = device(&devices, "/emmc2bus/mmc@7e340000");
    assert_eq!(emmc2.compatible(), Some("brcm,bcm2711-emmc2"));
    assert_eq!(
        emmc2.regs,
        [RegWindow {
            base: 0xfe34_0000,
            size: 0x100
        }]
    );
    assert_eq!(emmc2.irq_label(), "spi=126");
    assert_eq!(
        emmc2.dma,
        [DmaWindow {
            bus_base: 0xc000_0000,
            cpu_base: 0x0,
            size: 0x4000_0000,
        }]
    );

    let pwm1 = device(&devices, "/soc/pwm@7e20c800");
    assert_eq!(pwm1.compatible(), Some("brcm,bcm2835-pwm"));
    assert_eq!(
        pwm1.regs,
        [RegWindow {
            base: 0xfe20_c800,
            size: 0x28
        }]
    );
    assert_eq!(pwm1.irq_label(), "none");

    let rng = device(&devices, "/soc/rng@7e104000");
    assert_eq!(rng.compatible(), Some("brcm,bcm2711-rng200"));
    assert_eq!(
        rng.regs,
        [RegWindow {
            base: 0xfe10_4000,
            size: 0x28
        }]
    );
    assert_eq!(rng.irq_label(), "none");

    let gic = device(&devices, "/interrupt-controller@ff841000");
    assert_eq!(gic.compatible(), Some("arm,gic-400"));
    assert_eq!(
        gic.regs,
        [RegWindow {
            base: 0xff84_1000,
            size: 0x1000
        }]
    );
}

#[test]
fn appends_the_pi4_platform_device_from_live_windows() {
    let reg = |base, size| RegWindow { base, size };
    let device = |path: &str, compatible: &str, reg: RegWindow| DeviceSpec {
        genet_phy: None,
        path: path.to_string(),
        compatibles: alloc::vec![compatible.to_string()],
        regs: alloc::vec![reg],
        dma: alloc::vec![],
        interrupts: alloc::vec![],
    };
    let devices = alloc::vec![
        device(
            "/soc/mailbox@7e00b880",
            "brcm,bcm2835-mbox",
            reg(0xfe00_b880, 0x40)
        ),
        device(
            "/soc/gpio@7e200000",
            "brcm,bcm2711-gpio",
            reg(0xfe20_0000, 0xb4)
        ),
        device(
            "/soc/rng@7e104000",
            "brcm,bcm2711-rng200",
            reg(0xfe10_4000, 0x28)
        ),
    ];
    let augmented = with_pi4_platform(devices);
    let platform = augmented
        .iter()
        .find(|device| device.compatible() == Some("raven,pi4-platform"))
        .expect("platform device");
    assert_eq!(
        platform.regs,
        alloc::vec![reg(0xfe00_b880, 0x40), reg(0xfe20_0000, 0xb4)]
    );
    assert!(platform.interrupts.is_empty());

    for config in [
        include_str!("../../../init/pi4-rootfs-drivers.conf"),
        include_str!("../../../../profiles/pi4-release.d/drivers.conf"),
        include_str!("../../../../profiles/pi4-eink.d/drivers.conf"),
    ] {
        let drivers = parse_drivers(config).expect("shipped driver table");
        let platd = drivers
            .iter()
            .find(|driver| driver.name == "platd")
            .expect("platd");
        let plan = crate::platform::plan(platform, &platd.args).expect("platd launch plan");
        assert!(plan.rest.iter().any(|arg| arg == "dma=5:256"));
        for (opt_in, disk, wiring, expected) in [
            (false, true, (true, true), None),
            (true, false, (true, false), None),
            (true, true, (false, false), None),
            (true, false, (true, true), Some("pi4-pins=aux")),
            (true, true, (true, false), Some("pi4-pins=sdio")),
            (true, true, (true, true), Some("pi4-pins=both")),
        ] {
            let sdio = opt_in && disk && wiring.0;
            let aux = (opt_in && wiring.1).then_some(AuxWiring {
                mmio: reg(0xfe21_5000, 128),
                irq: GicInterrupt {
                    kind: InterruptKind::Spi,
                    number: 93,
                    trigger: 4,
                },
                shutdown: raven_pi4::bluetooth::ShutdownGpio::from_cells(0, 0).unwrap(),
            });
            let mut selected = plan.clone();
            assert_eq!(selected.radio_pins(sdio, aux), aux.is_some());
            assert_eq!(selected.grants(), plan.grants());
            assert_eq!(
                selected
                    .rest
                    .iter()
                    .find(|s| s.starts_with("pi4-pins="))
                    .map(String::as_str),
                expected
            );
            assert!(selected.rest.iter().any(|s| s
                == if expected.is_some() {
                    "gpio=4:240"
                } else {
                    "gpio=4:180"
                }));
            let mut wrong = plan.clone();
            wrong.regs[1].base += 4096;
            let original = wrong.clone();
            assert!(!wrong.radio_pins(sdio, aux));
            assert_eq!(wrong, original);
        }
        assert!(!drivers.iter().any(|driver| driver.name == "rng200"));
    }
}

#[test]
fn drivers_match_by_compatible_string() {
    let devices = parse(&decode_hex(FIXTURE_HEX)).unwrap();
    let drivers = parse_drivers(
        r#"
[[driver]]
name = "genet"
compatible = "brcm,bcm2711-genet-v5"
exec = "/usr/libexec/genet"

[[driver]]
name = "emmc2"
compatible = "brcm,bcm2711-emmc2"
exec = "/usr/libexec/emmc2"

[[driver]]
name = "pwm1"
compatible = "brcm,bcm2835-pwm"
exec = "/usr/libexec/pwm"

[[driver]]
name = "rng200"
compatible = "brcm,bcm2711-rng200"
exec = "/usr/libexec/rng200"

[[driver]]
name = "pci-only"
vendor = 0x1234
device = 0x11e8
exec = "/usr/libexec/dummy"
"#,
    )
    .unwrap();

    let matched = match_drivers(&devices, &drivers);
    assert_eq!(matched.len(), 4, "the PCI entry is not a platform match");
    let names: Vec<&str> = matched
        .iter()
        .map(|(_, driver)| driver.name.as_str())
        .collect();
    assert_eq!(names, ["genet", "emmc2", "pwm1", "rng200"]);
    let paths: Vec<&str> = matched
        .iter()
        .map(|(device, _)| device.path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "/scb/ethernet@7d580000",
            "/emmc2bus/mmc@7e340000",
            "/soc/pwm@7e20c800",
            "/soc/rng@7e104000",
        ]
    );
}

#[test]
fn reg_outside_the_parent_ranges_is_an_error() {
    assert_eq!(
        parse(&decode_hex(BAD_RANGES_HEX)),
        Err(DtbError::UnmappedReg)
    );
}

#[test]
fn truncated_blob_is_an_fdt_error() {
    let fixture = decode_hex(FIXTURE_HEX);
    assert_eq!(
        parse(&fixture[..20]).unwrap_err(),
        DtbError::Fdt(FdtError::TooShort)
    );
}
#[test]
#[ignore = "requires a firmware-expanded Pi 4 audio DTB"]
fn pi4_audio_live_tree() {
    let bytes = std::fs::read(std::env::var("RAVEN_AUDIO_DTB").unwrap()).unwrap();
    assert!(pi4_audio(&bytes).is_some());
}

#[test]
fn pwm_channel_requires_firmware_permission_and_dedicated_spi() {
    let mut irqs: Vec<_> = (0..7)
        .map(|i| GicInterrupt {
            kind: InterruptKind::Spi,
            number: 80 + i,
            trigger: 4,
        })
        .collect();
    assert_eq!(audio_channels(0x780, &irqs), 0);
    assert_eq!(audio_channels(1 << 4, &irqs), 1 << 4);
    irqs[4].number = 87;
    assert_eq!(audio_channels(1 << 4, &irqs), 0);
    let mask = audio_channels(0x7f5, &irqs);
    assert_eq!(mask, 0x65);
    let mut reads = Vec::new();
    let selected = idle_audio_channel(mask, |offset| {
        reads.push(offset);
        match offset {
            0x600 => Some(0x2000_0009), // Observed on the Pi: DMA6 active.
            0x500 => Some(0),
            _ => panic!("unexpected register {offset:#x}"),
        }
    });
    assert_eq!(selected, Some(5));
    assert_eq!(reads, [0x600, 0x500]);
}

#[test]
fn pwm_skips_occupied_and_unreadable_channels_without_probing_reserved_ones() {
    let mask = (1 << 6) | (1 << 3);
    assert_eq!(idle_audio_channel(mask, |_| Some(0)), Some(6));
    for status in [
        None,
        Some(1),
        Some(1 << 6),
        Some(1 << 8),
        Some(1 << 30),
        Some(1 << 31),
    ] {
        assert_eq!(
            idle_audio_channel(mask, |offset| {
                assert!(matches!(offset, 0x600 | 0x300));
                status
            }),
            None
        );
    }
    assert_eq!(idle_audio_channel(0, |_| panic!("no grants")), None);
}
