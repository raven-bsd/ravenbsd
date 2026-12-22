// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Finite SDIO controller probe in a separate platform process.
//! Handle 3 is the dedicated controller page. Handle 4 holds
//! the isolated IRQ source until exit. Bootstrap uses PIO with signals off.

use raven_abi::{errno::Errno, types::clock};
use raven_driver::MmioRegion;
use raven_pi4::sdio;
use raven_rt::console_println;
use raven_scheme::Client;

fn now() -> Result<i64, Errno> {
    let ts = raven_rt::clock_get(clock::MONOTONIC)?;
    Ok(ts
        .tv_sec
        .saturating_mul(1000)
        .saturating_add(ts.tv_nsec / 1_000_000))
}

fn clock() -> Result<u32, Errno> {
    let client = Client::new();
    let path = "plat:radio/sdio";
    for _ in 0..100 {
        if let Ok(handle) = client.open(path, 1) {
            let mut bytes = [0; 4];
            let read = client.read(handle, 0, &mut bytes);
            let _ = client.close(handle);
            if read? != 4 {
                return Err(Errno::EPROTO);
            }
            return Ok(u32::from_le_bytes(bytes));
        }
        raven_rt::nanosleep(5_000_000)?;
    }
    Err(Errno::ETIMEDOUT)
}

fn access(mmio: &mut MmioRegion, offset: usize, value: Option<u32>) -> Result<u32, Errno> {
    if let Some(word) = value {
        mmio.write_u32(offset, word).map_err(|_| Errno::EIO)?;
        Ok(0)
    } else {
        mmio.read_u32(offset).map_err(|_| Errno::EIO)
    }
}

/// Identify the card from the finite worker's transferred handles.
pub fn run(board: &str) -> Result<(), Errno> {
    if board != raven_pi4::radio::PI4_B {
        return Err(Errno::ENODEV);
    }
    let hz = clock()?;
    let window = raven_rt::map_mmio_mut(raven_abi::types::Handle(3), raven_driver::PAGE)?;
    let mut regs = MmioRegion::with_offset(window, 0, 256).map_err(|_| Errno::EINVAL)?;
    {
        let mut last_cmd = 0;
        let mut stage = "host";
        let mut rate = 0;
        let limit = now()?.saturating_add(1000);
        let mut io = |reg, v| access(&mut regs, reg, v).map_err(|_| sdio::Error::Protocol);
        let check = || {
            if now().is_ok_and(|t| t < limit) {
                Ok(())
            } else {
                Err(sdio::Error::Timeout)
            }
        };
        let result = (|| -> Result<_, sdio::Error> {
            rate = sdio::initialize_host(&mut io, hz, check)?;
            // Supply at least 74 identification clocks before CMD5.
            raven_rt::nanosleep(2_000_000).map_err(|_| sdio::Error::Timeout)?;
            let mut issue = |cmd: raven_pi4::command::EncodedCommand, bytes: &mut [u8]| {
                check()?;
                last_cmd = cmd.command >> 8;
                let response = sdio::pio(&mut io, cmd, bytes, check)?;
                // NetBSD sdmmc_io_send_op_cond: allow the card 10 ms after
                // a not-ready CMD5. Never delay the initial voltage query.
                if last_cmd == 5 && cmd.argument != 0 && response & (1 << 31) == 0 {
                    raven_rt::nanosleep(10_000_000).map_err(|_| sdio::Error::Timeout)?;
                    check()?;
                }
                Ok(response)
            };
            stage = "enumeration";
            let mut card = sdio::Card::probe(&mut issue, 100)?;
            console_println!("platd: SDIO CIS accepted product={:#06x}", card.product());
            stage = "function 1";
            card.enable(1, 64, 100)?;
            stage = "ALP clock";
            let identity = card.bwfm_chip(|us| {
                raven_rt::nanosleep(u64::from(us) * 1000).map_err(|_| sdio::Error::Timeout)?;
                check()?;
                stage = "ChipCommon";
                Ok(())
            });
            card.release(1)?;
            let (chip, rev) = identity?;
            Ok((card.product(), chip, rev))
        })();
        let (product, chip, rev) = result.map_err(|e| {
            match e {
                sdio::Error::Clock(base, version) => {
                    console_println!("platd: SDIO divider base={base} version={version:#06x}")
                }
                sdio::Error::Ocr(ocr) => console_println!("platd: SDIO CMD5 R4={ocr:#010x}"),
                sdio::Error::Manfid(vendor, product) => {
                    console_println!("platd: SDIO CIS vendor={vendor:#06x} product={product:#06x}")
                }
                _ => {}
            }
            if last_cmd != 0 {
                console_println!("platd: SDIO clock={rate} last CMD{last_cmd}");
            }
            console_println!("platd: SDIO identification: {e:?} stage={stage}");
            if e == sdio::Error::Timeout {
                Errno::ETIMEDOUT
            } else {
                Errno::EIO
            }
        })?;
        console_println!("platd: SDIO {rate} Hz product={product:#x} chip={chip:#x} rev={rev}");
        if raven_pi4::radio::wifi_firmware(chip, rev, board).is_none() {
            console_println!("platd: WLAN deferred: no approved firmware for chip and board");
            return Err(Errno::ENODEV);
        }
        console_println!("platd: WLAN identified; firmware startup deferred");
    }
    Ok(())
}
