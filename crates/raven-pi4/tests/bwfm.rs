// SPDX-License-Identifier: BSD-3-Clause
//! Exercise firmware staging only in RAM, with no board attached.
#![cfg(feature = "bwfm")]
use raven_pi4::sdio::download;

fn package() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../proprietary/firmware/cypress")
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
