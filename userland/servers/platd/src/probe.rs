// SPDX-License-Identifier: BSD-3-Clause
//! Finite controller probes. Each runs in a separate platform process.
//! Handle 3 is the dedicated controller page. For SDIO, handle 4 holds
//! the isolated IRQ source until exit. Bootstrap uses PIO with signals off.

use raven_abi::{errno::Errno, types::clock};
use raven_driver::MmioRegion;
use raven_pi4::{bluetooth, sdio};
use raven_rt::console_println;
use raven_scheme::Client;

fn now() -> Result<i64, Errno> {
    let ts = raven_rt::clock_get(clock::MONOTONIC)?;
    Ok(ts
        .tv_sec
        .saturating_mul(1000)
        .saturating_add(ts.tv_nsec / 1_000_000))
}

fn clock(sdio: bool) -> Result<u32, Errno> {
    let client = Client::new();
    let path = if sdio {
        "plat:radio/sdio"
    } else {
        "plat:radio/aux"
    };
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

pub(super) fn run(wifi: bool) -> Result<(), Errno> {
    let hz = clock(wifi)?;
    let mut regs = super::program::map_mmio(3, if wifi { 256 } else { 128 })?;
    if wifi {
        let limit = now()?.saturating_add(1000);
        let mut io = |reg, v| access(&mut regs, reg, v).map_err(|_| sdio::Error::Protocol);
        let check = || {
            if now().is_ok_and(|t| t < limit) {
                Ok(())
            } else {
                Err(sdio::Error::Timeout)
            }
        };
        let mut identify = || -> Result<_, sdio::Error> {
            let rate = sdio::initialize_host(&mut io, hz, check)?;
            // Supply at least 74 identification clocks before CMD5.
            raven_rt::nanosleep(2_000_000).map_err(|_| sdio::Error::Timeout)?;
            let mut issue = |cmd, bytes: &mut [u8]| {
                check()?;
                sdio::pio(&mut io, cmd, bytes, check)
            };
            let mut card = sdio::Card::probe(&mut issue, 100)?;
            card.enable(1, 64, 100)?;
            let (chip, rev) = card.bwfm_chip()?;
            Ok((rate, card.product(), chip, rev))
        };
        let (rate, product, chip, rev) = identify().map_err(|e| {
            console_println!("platd: SDIO identification: {e:?}");
            Errno::EIO
        })?;
        console_println!("platd: SDIO {rate} Hz product={product:#x} chip={chip:#x} rev={rev}");
        raven_pi4::radio::wifi_firmware(chip, rev, "raspberrypi,4-model-b").ok_or(Errno::ENODEV)?;
        console_println!("platd: WLAN deferred: firmware and regulatory inputs required");
    } else {
        let mut aux = bluetooth::Aux::new(|reg, v| {
            access(&mut regs, reg, v).map_err(|_| bluetooth::Error::Transport)
        });
        aux.configure(hz, 115_200).map_err(|_| Errno::EIO)?;
        let version = bluetooth::probe_version(&mut |command, event, timeout| {
            let deadline = now()
                .map_err(|_| bluetooth::Error::Transport)?
                .saturating_add(i64::from(timeout));
            aux.exchange(command, event, || {
                if now().is_ok_and(|t| t < deadline) {
                    Ok(())
                } else {
                    Err(bluetooth::Error::Transport)
                }
            })
        });
        let (manufacturer, hci, lmp) = version.map_err(|_| Errno::EPROTO)?;
        console_println!(
            "platd: BT manufacturer={manufacturer:#x} HCI={hci:#x} LMP={lmp:#x}; approved patch required"
        );
    }
    Ok(())
}
