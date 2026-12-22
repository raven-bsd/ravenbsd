// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Exercise firmware staging only in RAM, with no board attached.
#![cfg(feature = "bwfm")]
use raven_pi4::sdio::download;
use raven_pi4::{bluetooth, firmware::Package, sdio};

fn package() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../proprietary/firmware/cypress")
}

const BOARD: &str = "raspberrypi,4-model-b";

fn approved() -> Package<'static> {
    Package::verify(include_bytes!(
        "../../../proprietary/firmware/cypress/SHA256SUMS"
    ))
    .unwrap()
}

fn inputs() -> [Vec<u8>; 5] {
    [
        "SHA256SUMS",
        "wifi/brcmfmac43455-sdio.bin",
        "wifi/brcmfmac43455-sdio.raspberrypi,4-model-b.txt",
        "wifi/cyfmac43455-sdio.clm_blob",
        "bluetooth/BCM4345C0.hcd",
    ]
    .map(|p| std::fs::read(package().join(p)).unwrap())
}

#[test]
fn live_chip_rechecked_before_passive_reset_and_upload() {
    let [_, code, nvram, clm, _] = inputs();
    for (id, err) in [
        (0x10054345, sdio::Error::Unsupported),
        (0x10064345, sdio::Error::Timeout),
    ] {
        let image = approved()
            .wifi((0x4345, 6), BOARD, &code, &nvram, &clm)
            .unwrap();
        let result = image.stage_on_bus(
            || Ok(()),
            |_| panic!(),
            |addr, write, data| {
                assert!(!write);
                match addr {
                    0x18000000 => data.copy_from_slice(&u32::to_le_bytes(id)),
                    0x180000fc => return Err(sdio::Error::Timeout),
                    _ => panic!(),
                }
                Ok(())
            },
        );
        assert_eq!(result.err(), Some(err));
    }
}

#[test]
fn runtime_verifies_each_radio_before_writing_and_keeps_failures_independent() {
    let [mut sums, mut code, mut nvram, mut clm, mut patch] = inputs();
    sums[0] ^= 1;
    assert!(Package::verify(&sums).is_none());
    sums[0] ^= 1;
    let package = Package::verify(&sums).unwrap();
    let wifi = |chip, board, code: &[u8], nvram: &[u8], clm: &[u8]| {
        package
            .wifi(chip, board, code, nvram, clm)
            .and_then(|image| {
                image.download(0xc0000, || Ok(()), |_, _, _| panic!("unverified write"))
            })
            .err()
    };
    let bad = Some(sdio::Error::Firmware);
    let chip = (0x4345, 6);
    assert_eq!(wifi((chip.0, 9), BOARD, &code, &nvram, &clm), bad);
    assert_eq!(
        wifi(chip, "raspberrypi,3-model-b-plus", &code, &nvram, &clm),
        bad
    );
    assert_eq!(wifi(chip, BOARD, &code, &nvram, &[]), bad);
    code[0] ^= 1;
    assert_eq!(wifi(chip, BOARD, &code, &nvram, &clm), bad);
    code[0] ^= 1;
    nvram[0] ^= 1;
    assert_eq!(wifi(chip, BOARD, &code, &nvram, &clm), bad);
    nvram[0] ^= 1;
    clm[0] ^= 1;
    assert_eq!(wifi(chip, BOARD, &code, &nvram, &clm), bad);
    assert!(package.bluetooth(BOARD, &patch).is_ok());
    assert!(package.bluetooth("other", &patch).is_err());
    clm[0] ^= 1;
    patch[3] ^= 1;
    assert!(raven_pi4::radio::Hcd::new(&patch).is_some());
    assert_eq!(
        package.bluetooth(BOARD, &patch).err(),
        Some(bluetooth::Error::Firmware)
    );
    assert!(package.wifi(chip, BOARD, &code, &nvram, &clm).is_ok());
}

#[test]
fn runtime_clm_is_bound_to_the_uploaded_pair_and_deadline() {
    use raven_pi4::bcdc::Control;
    let [sums, code, nvram, clm, _] = inputs();
    let package = Package::verify(&sums).unwrap();
    let image = || {
        package
            .wifi((0x4345, 6), BOARD, &code, &nvram, &clm)
            .unwrap()
    };
    let expired = || Err(sdio::Error::Timeout);
    assert_eq!(
        image().download(0xc0000, expired, |_, _, _| panic!()).err(),
        Some(sdio::Error::Timeout)
    );
    for timeout in [true, false] {
        let mut ram = vec![0; 0xc0000];
        let staged = image()
            .download(
                0xc0000,
                || Ok(()),
                |address, write, data| {
                    let i = (address - 0x198000) as usize;
                    let dest = &mut ram[i..i + data.len()];
                    if write {
                        dest.copy_from_slice(data);
                    } else {
                        data.copy_from_slice(dest);
                    }
                    Ok(())
                },
            )
            .unwrap();
        assert!(ram.starts_with(&code));
        assert_eq!(staged.vector().to_le_bytes(), code[..4]);
        let mut received = Vec::new();
        let overdue = std::cell::Cell::new(false);
        let result = staged.load_clm(
            &mut Control::default(),
            &mut [0; 1436],
            || if overdue.get() { expired() } else { Ok(()) },
            |buf, n| {
                received.extend_from_slice(&buf[36..n]);
                buf[4..8].fill(0);
                overdue.set(timeout);
                Ok(16)
            },
        );
        if timeout {
            assert_eq!(result, Err(sdio::Error::Timeout));
            assert_eq!(received, clm[..1400]);
        } else {
            assert_eq!(result, Ok(()));
            assert_eq!(received, clm);
        }
    }
}

#[test]
fn runtime_patch_requires_live_version_name_and_one_budget() {
    use bluetooth::Error;
    let [sums, _, _, _, patch] = inputs();
    let package = Package::verify(&sums).unwrap();
    for (manufacturer, revision, lmp, name, timeout, result) in [
        (14, 0, 0x6119u16, "BCM4345C0", false, Err(Error::Identity)),
        (15, 1, 0x6119, "BCM4345C0", false, Err(Error::Identity)),
        (15, 0, 0x6606, "BCM4345C0", false, Err(Error::Identity)),
        (15, 0, 0x6119, "BCM4345C5", false, Err(Error::Identity)),
        (15, 0, 0x6119, "BCM4345C0", true, Err(Error::Timeout)),
        (15, 0, 0x6119, "BCM4345C0", false, Ok(())),
    ] {
        let mut vendor = 0;
        let mut resets = 0;
        let remaining = std::cell::Cell::new(12000);
        let mut delays = Vec::new();
        let installed = package.bluetooth(BOARD, &patch).unwrap().install(
            &mut |frame, reply, limit| {
                assert!(limit > 0 && limit <= remaining.get());
                let opcode = u16::from_le_bytes([frame[1], frame[2]]);
                reply.fill(0);
                let n = match opcode {
                    0x0c03 => {
                        resets += 1;
                        0
                    }
                    0x1001 => {
                        reply[7..15].copy_from_slice(&[
                            9,
                            revision,
                            0,
                            9,
                            manufacturer,
                            0,
                            lmp as u8,
                            (lmp >> 8) as u8,
                        ]);
                        8
                    }
                    0x0c14 => {
                        reply[7..7 + name.len()].copy_from_slice(name.as_bytes());
                        248
                    }
                    _ => {
                        assert_eq!(opcode & 0xfc00, 0xfc00);
                        vendor += 1;
                        if timeout {
                            remaining.set(10);
                        }
                        0
                    }
                };
                reply[..7].copy_from_slice(&[4, 14, 4 + n, 1, frame[1], frame[2], 0]);
                Ok(7 + usize::from(n))
            },
            || Ok(remaining.get()),
            |ms| {
                delays.push(ms);
                remaining.set(remaining.get() - ms);
                Ok(())
            },
        );
        assert_eq!(installed, result);
        match result {
            Err(Error::Identity) => assert_eq!(vendor, 0),
            Err(Error::Timeout) => {
                assert_eq!(vendor, 1);
                assert!(delays.is_empty());
            }
            Ok(()) => {
                assert_eq!(
                    vendor,
                    1 + raven_pi4::radio::Hcd::new(&patch).unwrap().count()
                );
                assert_eq!(resets, 2);
                assert_eq!(delays, [1000, 4000]);
            }
            _ => panic!(),
        }
    }
}

#[test]
fn cypress_radio_set_validates_before_ram_staging() {
    let dir = package().join("wifi");
    let board = "raspberrypi,4-model-b";
    let fw = raven_pi4::radio::wifi_firmware(0x4345, 6, board).unwrap();
    let code = std::fs::read(dir.join(fw.code)).unwrap();
    let calibration = std::fs::read(dir.join(fw.nvram)).unwrap();
    check_ram(&code, &calibration);
    for (binary, nvram) in [
        (&code[1..], &calibration[..]),
        (&code[..], &calibration[1..]),
    ] {
        assert!(
            download(
                &approved(),
                (0x4345, 6),
                board,
                0xc0000,
                binary,
                nvram,
                |_, _, _| panic!("unverified write")
            )
            .is_err()
        );
    }
}

#[test]
fn cypress_patch_has_complete_hcd_records() {
    let patch = std::fs::read(package().join("bluetooth/BCM4345C0.hcd")).unwrap();
    let commands = raven_pi4::radio::Hcd::new(&patch).unwrap();
    assert_eq!(commands.map(<[u8]>::len).sum::<usize>(), patch.len());
    assert!(raven_pi4::radio::Hcd::new(&patch[..patch.len() - 1]).is_none());
}

#[test]
#[ignore = "requires RAVEN_BWFM_DIR pointing to NetBSD external/broadcom/bwfm/dist"]
fn verified_upload_and_corrupt_readback() {
    let dir = std::path::PathBuf::from(std::env::var_os("RAVEN_BWFM_DIR").unwrap());
    let board = "raspberrypi,4-model-b";
    let fw = raven_pi4::radio::wifi_firmware(0x4345, 6, board).unwrap();
    let code = std::fs::read(dir.join(fw.code)).unwrap();
    let calibration = std::fs::read(dir.join(fw.nvram)).unwrap();
    let cypress = package().join("wifi");
    let other_code = std::fs::read(cypress.join(fw.code)).unwrap();
    let other_calibration = std::fs::read(cypress.join(fw.nvram)).unwrap();
    for (binary, nvram) in [(&code, &other_calibration), (&other_code, &calibration)] {
        assert!(
            download(
                &approved(),
                (0x4345, 6),
                board,
                0xc0000,
                binary,
                nvram,
                |_, _, _| panic!("mixed firmware")
            )
            .is_err()
        );
    }
    check_ram(&code, &calibration);
}

fn check_ram(code: &[u8], calibration: &[u8]) {
    let board = "raspberrypi,4-model-b";
    for corrupt in [false, true] {
        let mut ram = vec![0xff; 0xc0000];
        let result = download(
            &approved(),
            (0x4345, 6),
            board,
            ram.len() as u32,
            code,
            calibration,
            |address, write, data| {
                let offset = (address - 0x198000) as usize;
                let region = &mut ram[offset..offset + data.len()];
                assert!(data.len() <= 512 && data.len().is_multiple_of(4));
                if write {
                    region.copy_from_slice(data);
                } else {
                    data.copy_from_slice(region);
                    if corrupt {
                        data[0] ^= 1;
                    }
                }
                Ok(())
            },
        );
        if corrupt {
            assert!(result.is_err());
            assert_eq!(ram.last(), Some(&0xff));
        } else {
            assert_eq!(result.unwrap().to_le_bytes(), code[..4]);
            assert!(ram.starts_with(code));
            let last = &ram[ram.len() - 4..];
            assert_eq!(last[0], !last[2]);
            assert_eq!(last[1], !last[3]);
        }
    }
    let mut calibration = calibration.to_vec();
    calibration[0] ^= 1;
    assert!(
        download(
            &approved(),
            (0x4345, 6),
            board,
            0xc0000,
            code,
            &calibration,
            |_, _, _| panic!("wrong calibration")
        )
        .is_err()
    );
}
