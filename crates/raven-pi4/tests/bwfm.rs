// SPDX-License-Identifier: BSD-3-Clause
//! Use locally supplied NetBSD firmware only in RAM, with no board attached.
#![cfg(feature = "bwfm")]
use raven_pi4::sdio::download;

#[test]
#[ignore = "requires RAVEN_BWFM_DIR pointing to NetBSD external/broadcom/bwfm/dist"]
fn verified_upload_and_corrupt_readback() {
    let dir = std::path::PathBuf::from(std::env::var_os("RAVEN_BWFM_DIR").unwrap());
    let board = "raspberrypi,4-model-b";
    let fw = raven_pi4::radio::wifi_firmware(0x4345, 6, board).unwrap();
    let code = std::fs::read(dir.join(fw.code)).unwrap();
    let mut calibration = std::fs::read(dir.join(fw.nvram)).unwrap();
    for corrupt in [false, true] {
        let mut ram = vec![0xff; 0xc0000];
        let result = download(
            (0x4345, 6),
            board,
            ram.len() as u32,
            &code,
            &calibration,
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
            assert!(ram.starts_with(&code));
            let last = &ram[ram.len() - 4..];
            assert_eq!(last[0], !last[2]);
            assert_eq!(last[1], !last[3]);
        }
    }
    calibration[0] ^= 1;
    assert!(
        download(
            (0x4345, 6),
            board,
            0xc0000,
            &code,
            &calibration,
            |_, _, _| panic!("wrong calibration")
        )
        .is_err()
    );
}
