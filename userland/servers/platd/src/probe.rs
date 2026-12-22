// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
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

pub(super) fn run(wifi: bool, board: &str) -> Result<(), Errno> {
    if board != raven_pi4::radio::PI4_B {
        return Err(Errno::ENODEV);
    }
    let hz = clock(wifi)?;
    let mut regs = super::program::map_mmio(3, if wifi { 256 } else { 128 })?;
    if wifi {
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
    } else {
        let mut opcode = 0;
        let mut tx = 0;
        let mut rx = 0;
        let mut aux = bluetooth::Aux::new(|reg, v| {
            let word = access(&mut regs, reg, v).map_err(|_| bluetooth::Error::Transport)?;
            // Count FIFO accesses across the probe without recording payloads.
            if reg == 0x40 {
                if v.is_some() {
                    tx += 1;
                } else {
                    rx += 1;
                }
            }
            Ok(word)
        });
        aux.configure(hz, 115_200).map_err(|_| Errno::EIO)?;
        let identity = bluetooth::probe_identity(&mut |command, event, timeout| {
            opcode = u16::from_le_bytes([command[1], command[2]]);
            let deadline = now()
                .map_err(|_| bluetooth::Error::Transport)?
                .saturating_add(i64::from(timeout));
            aux.exchange(command, event, || {
                if now().map_err(|_| bluetooth::Error::Transport)? < deadline {
                    Ok(())
                } else {
                    Err(bluetooth::Error::Timeout)
                }
            })
        });
        let identity = identity.map_err(|error| {
            console_println!("platd: AUX HCI={opcode:#06x} {error:?} total tx={tx} rx={rx}");
            // STAT is non-destructive. Reading IO or LSR would drain data
            // or clear the overrun indication.
            if let (Ok(stat), Ok(control), Ok(baud)) = (
                regs.read_u32(0x64),
                regs.read_u32(0x60),
                regs.read_u32(0x68),
            ) {
                console_println!("platd: AUX STAT={stat:#010x} CNTL={control:#x} BAUD={baud}");
            }
            match error {
                bluetooth::Error::Timeout => Errno::ETIMEDOUT,
                bluetooth::Error::Overrun | bluetooth::Error::Transport => Errno::EIO,
                _ => Errno::EPROTO,
            }
        })?;
        let (manufacturer, hci, lmp) = identity.version;
        console_println!("platd: BT manufacturer={manufacturer:#x} HCI={hci:#x} LMP={lmp:#x}");
        match identity.patch {
            Some(file) => console_println!("platd: BT Local Name verified: {file}; patch deferred"),
            None => console_println!("platd: BT no patch matches version and Local Name"),
        }
    }
    Ok(())
}
