// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Two real virtio rings and deterministic controller transports in one guest.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]

use raven_pi4::{bluetooth, radio::H4, sdio};
use raven_proto_net::socket::{Response, SocketRequest};
use raven_proto_net::{IfaceRequest, IfaceResponse};
use raven_rt::entry;
use raven_scheme::Client;

mod controllers;
#[cfg(feature = "hosted")]
mod hosted;
#[cfg(any(feature = "firmware", feature = "hosted"))]
mod keyboard_peer;
mod passive;
#[cfg(feature = "hosted")]
mod profile;
mod sdio_timing;

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    let result = match args.get(1) {
        #[cfg(feature = "firmware")]
        Some("firmware") => verify_ufs(args),
        #[cfg(feature = "hosted")]
        Some(role) if role.starts_with("profile-") => profile::worker(role),
        #[cfg(feature = "hosted")]
        Some("wlan-sim") => hosted::wlan(),
        #[cfg(feature = "hosted")]
        Some("btkbd-sim") => hosted::keyboard(),
        #[cfg(feature = "hosted")]
        Some("btkbd-events") => hosted::keyboard_events(),
        #[cfg(feature = "hosted")]
        Some("ungranted") => hosted::ungranted(),
        #[cfg(feature = "hosted")]
        Some("transferred") => hosted::transferred(),
        #[cfg(feature = "hosted")]
        Some("hosted") => hosted::check(),
        mode => exercise(mode),
    };
    if result.is_none() {
        raven_rt::console_println!("pi4-radio: failed");
        return 1;
    }
    raven_rt::console_println!("pi4-radio: ok");
    0
}

#[cfg(feature = "firmware")]
fn verify_ufs(args: raven_rt::Args) -> Option<()> {
    extern crate alloc;
    use pi4_radio::firmware;
    use raven_abi::{errno::Errno, types::clock};
    use raven_pi4::radio::PI4_B;
    let client = Client::new();
    let wifi: usize = args.get(2)?.parse().ok()?;
    let bt: usize = args.get(3)?.parse().ok()?;
    let mut space = alloc::vec::Vec::new();
    space.try_reserve_exact(wifi.max(bt)).ok()?;
    space.resize(wifi.max(bt), 0);
    let now = || {
        let ts = raven_rt::clock_get(clock::MONOTONIC)?;
        u64::try_from(
            ts.tv_sec
                .saturating_mul(1000)
                .saturating_add(ts.tv_nsec / 1_000_000),
        )
        .map_err(|_| Errno::EIO)
    };
    let deadline = now().ok()?.checked_add(30_000)?;
    let check = || {
        if now()? >= deadline {
            Err(Errno::ETIMEDOUT)
        } else {
            Ok(())
        }
    };
    // Board and ChipCommon inputs are simulated; no physical grants.
    let chip = (0x4345, 6);
    let expired = || Err(Errno::ETIMEDOUT);
    for (actual, expected) in [
        (
            firmware::bluetooth(&client, PI4_B, &mut space, expired).err(),
            Errno::ETIMEDOUT,
        ),
        (
            firmware::bluetooth(&client, PI4_B, &mut space[..bt.checked_sub(1)?], check).err(),
            Errno::ENOBUFS,
        ),
        (
            firmware::wifi(
                &client,
                chip,
                PI4_B,
                &mut space[..wifi.checked_sub(1)?],
                check,
            )
            .err(),
            Errno::ENOBUFS,
        ),
    ] {
        if actual != Some(expected) {
            raven_rt::console_println!("pi4-radio: firmware expected {expected:?} got {actual:?}");
            return None;
        }
    }
    raven_rt::console_println!("pi4-radio: UFS deadline and short buffers rejected");
    let image = firmware::wifi(&client, chip, PI4_B, &mut space[..wifi], check)
        .inspect_err(|error| raven_rt::console_println!("pi4-radio: UFS Wi-Fi error {error:?}"))
        .ok()?;
    raven_rt::console_println!("pi4-radio: UFS Wi-Fi exact budget and hashes ok");
    sdio_timing::verify();
    assert!(matches!(
        exercise_card(Some((image, &check, None)))?,
        CardProbe::Staged
    ));
    raven_rt::console_println!("pi4-radio: SDIO AI discovery CR4 halted TCM readback ok");
    for (mailbox, expect, message) in [
        (
            0x30008,
            CardProbe::Retired,
            "SDIO wrong mailbox version retired",
        ),
        (0x40008, CardProbe::Booted, "SDIO CR4 boot and CLM ready"),
    ] {
        let image = firmware::wifi(&client, chip, PI4_B, &mut space[..wifi], check).ok()?;
        assert!(
            core::mem::discriminant(&exercise_card(Some((image, &check, Some(mailbox))))?)
                == core::mem::discriminant(&expect)
        );
        raven_rt::console_println!("pi4-radio: {message}");
    }
    controllers::patch(&client, &mut space[..bt], deadline, now)?;
    raven_rt::console_println!("pi4-radio: UFS Bluetooth HCD verified");
    Some(())
}

fn exercise(mode: Option<&str>) -> Option<()> {
    use sdio::Controller::{Emmc2, Sdio};
    let mut hosts = sdio::SharedHosts::default();
    let mut masks = [3, 0x100];
    let [disk, wifi] = hosts.dispatch(
        |_| 0x101,
        |controller, value| {
            let signal = &mut masks[controller as usize];
            if let Some(new) = value {
                *signal = new;
            }
            *signal
        },
    );
    if masks != [0, 0] || hosts.complete(Emmc2, wifi?).is_some() {
        return None;
    }
    hosts.retire(Sdio);
    if hosts.complete(Emmc2, disk?) != Some(3) {
        return None;
    }
    raven_rt::console_println!("pi4-radio: simulated shared IRQ disk survived WLAN exit");
    let mut steps = 0;
    let mut uart = |frame: &[u8], out: &mut [u8], _: u32| {
        let expected = [
            0x0c03, 0x0c14, 0xfc2e, 0xfc4c, 0xfc4e, 0x0c03, 0x200b, 0x200c, 0x200c,
        ];
        if frame[0] != 1 || u16::from_le_bytes([frame[1], frame[2]]) != expected[steps] {
            return Err(bluetooth::Error::Transport);
        }
        let mut event = [0; 255];
        event[..7].copy_from_slice(&[4, 14, 4, 1, frame[1], frame[2], 0]);
        if steps == 1 {
            event[2] = 252;
            event[7] = b'Q';
        }
        steps += 1;
        let mut decoder = H4::<258>::default();
        for &byte in &event[..3 + usize::from(event[2])] {
            if let Ok(Some(packet)) = decoder.push(byte) {
                out[..packet.len()].copy_from_slice(packet);
                return Ok(packet.len());
            }
        }
        Err(bluetooth::Error::Transport)
    };
    bluetooth::initialize(&mut uart, b"Q", &[0x4c, 0xfc, 1, 0, 0x4e, 0xfc, 0], |_| {}).ok()?;
    bluetooth::scan_le(&mut uart, true).ok()?;
    let mut reports = 0;
    bluetooth::le_reports(&[4, 0x3e, 12, 2, 1, 0, 0, 1, 2, 3, 4, 5, 6, 0, 0xc0], |r| {
        if r.rssi == -64 {
            reports += 1;
        }
    })
    .ok()?;
    bluetooth::scan_le(&mut uart, false).ok()?;
    if steps != 9 || reports != 1 {
        return None;
    }
    raven_rt::console_println!("pi4-radio: simulated H4 reset patch LE scan passed");
    controllers::keyboard().ok()?;
    raven_rt::console_println!("pi4-radio: simulated HID approval reconnect release passed");
    sdio_timing::verify();
    match exercise_card(
        #[cfg(feature = "firmware")]
        None,
    )? {
        CardProbe::Frames(bus) => exercise_network(mode, bus),
        #[cfg(feature = "firmware")]
        CardProbe::Staged | CardProbe::Booted | CardProbe::Retired => None,
    }
}

#[cfg(feature = "firmware")]
type Upload<'a> = (
    raven_pi4::firmware::Wifi<'a>,
    &'a dyn Fn() -> Result<(), raven_abi::errno::Errno>,
    Option<u32>,
);

enum CardProbe {
    #[cfg(feature = "firmware")]
    Staged,
    #[cfg(feature = "firmware")]
    Booted,
    #[cfg(feature = "firmware")]
    Retired,
    Frames(sdio::Sdpcm),
}

fn exercise_card(#[cfg(feature = "firmware")] upload: Option<Upload<'_>>) -> Option<CardProbe> {
    let mut window = [0; 4];
    #[cfg(feature = "firmware")]
    let mailbox = upload.as_ref().and_then(|u| u.2);
    #[cfg(feature = "firmware")]
    let mailbox_written = core::cell::Cell::new(false);
    #[cfg(feature = "firmware")]
    let mut model = controllers::chip_model(mailbox.unwrap_or(0), &mailbox_written);
    #[cfg(feature = "firmware")]
    let mut clm = controllers::ClmFifo::default();
    let mut clock = 0;
    let mut ioex = 4;
    let mut fbr = [0, 1];
    let mut fbr2 = [0, 0];
    let mut fifo = &[13, 0, 242, 255, 0, 0, 0, 12, 0, 3, 0, 0, 9, 0, 0, 0][..];
    let mut fail_block = true;
    let mut fail_ready = true;
    let mut fail_cis = true;
    // Independent wire expectations for a mixed-length SDMMC region read.
    let mut region = [
        (0x1c020040, 4096, 1),
        (0x1c220002, 128, 2),
        (0x1423000c, 12, 3),
    ]
    .into_iter();
    let mut host = |cmd: raven_pi4::EncodedCommand, data: &mut [u8]| {
        Ok(match cmd.command >> 8 {
            5 => 0xa0ff8000,
            3 => 0x12340000,
            7 => 0,
            52 => match (cmd.argument >> 9) & 0x1ffff {
                reg @ (2 | 0x110 | 0x111 | 0x210 | 0x211) => {
                    let value = cmd.argument as u8;
                    let write = cmd.argument >> 31 != 0;
                    if write && reg == 2 && value & 2 != 0 && ioex & 2 == 0 {
                        assert_eq!((fbr, fbr2), ([64, 0], [0, 2]));
                    }
                    #[cfg(feature = "firmware")]
                    if mailbox.is_some() && write && reg == 2 && value & 4 != 0 && ioex & 4 == 0 {
                        assert!(
                            mailbox_written.get(),
                            "function 2 enabled before the firmware mailbox"
                        );
                    }
                    let slot = match reg {
                        2 => &mut ioex,
                        0x110 | 0x111 => &mut fbr[(reg - 0x110) as usize],
                        _ => &mut fbr2[(reg - 0x210) as usize],
                    };
                    if write {
                        *slot = value;
                        if reg == 0x211 && fail_block {
                            fail_block = false;
                            return Err(sdio::Error::Timeout);
                        }
                    }
                    u32::from(*slot)
                }
                3 if fail_ready => {
                    fail_ready = false;
                    return Err(sdio::Error::Protocol);
                }
                3 => u32::from(ioex),
                10 => 0x10,
                0x100 => 0x4f, // Extended interface with the unrelated CSA bit set.
                0x101 => 0x28,
                0x10a => 0x11,
                0x200 => 0x80,
                0x20a => 0x12,
                reg @ 0x1000..=0x1006 => {
                    [0x20, 4, 0xd0, 2, 0x45, 0x43, 0xff][(reg - 0x1000) as usize]
                }
                0x1102 if fail_cis => {
                    fail_cis = false;
                    (1 << 11) | 0xd0 // R5 ERROR with the expected data byte.
                }
                reg @ 0x1100..=0x1106 => {
                    [0x20, 4, 0xd0, 2, 0xa6, 0xa9, 0xff][(reg - 0x1100) as usize]
                }
                0x1200 => 0xff,
                reg @ 0x1000a..=0x1000c => {
                    window[(reg - 0x10009) as usize] = cmd.argument as u8;
                    0
                }
                0x1000e => {
                    if cmd.argument >> 31 != 0 {
                        clock = cmd.argument & 0xff;
                    }
                    clock | if clock & 0x10 != 0 { 0xc0 } else { 0x40 }
                }
                _ => 0,
            },
            53 if clock == 0 && cmd.argument >> 28 == 1 => {
                let (argument, length, value) = region.next().ok_or(sdio::Error::Protocol)?;
                assert_eq!((cmd.argument, data.len()), (argument, length));
                data.fill(value);
                0
            }
            53 if matches!(clock, 0x21 | 0x12) && (cmd.argument >> 26) & 0x1d == 5 => {
                assert_eq!(cmd.argument & 0x0300_0000, 0x0100_0000);
                let count = (cmd.argument & 511) as usize;
                let length = if cmd.argument & (1 << 27) != 0 {
                    count * usize::from(u16::from_le_bytes(fbr))
                } else if count == 0 {
                    512
                } else {
                    count
                };
                assert_eq!(data.len(), length);
                let address = u32::from_le_bytes(window) | ((cmd.argument >> 9) & 0x7fff);
                let write = cmd.argument >> 31 != 0;
                if address == 0x18000000 && !write && data.len() == 4 {
                    assert_eq!(cmd.argument, 0x1500_0004);
                    data.copy_from_slice(&0x10064345u32.to_le_bytes());
                } else {
                    #[cfg(feature = "firmware")]
                    {
                        let was_written = mailbox_written.get();
                        model(address, write, data)?;
                        if !was_written && mailbox_written.get() {
                            assert_eq!(ioex & 4, 0, "function 2 must be held disabled");
                        }
                    }
                    #[cfg(not(feature = "firmware"))]
                    return Err(sdio::Error::Protocol);
                }
                0
            }
            #[cfg(feature = "firmware")]
            53 if clock == 0x10 && (cmd.argument >> 28) & 7 == 2 => {
                let write = cmd.argument >> 31 != 0;
                let count = cmd.argument as usize & 511;
                let len = if cmd.argument & (1 << 27) != 0 {
                    usize::from(u16::from_le_bytes(fbr2)) * count
                } else if count == 0 {
                    512
                } else {
                    count
                };
                assert_eq!(len, data.len());
                assert_eq!(
                    cmd.argument & 0x07fffe00,
                    if write { 0x05000000 } else { 0x01000000 }
                );
                clm.exchange(write, data)?;
                0
            }
            53 if cmd.argument == 0xa5000010 => {
                assert_eq!(
                    data,
                    &[14, 0, 241, 255, 0, 0, 0, 12, 0, 0, 0, 0, 1, 2, 0, 0]
                );
                0
            }
            53 if cmd.argument == (0x21000000 | data.len() as u32) && data.len() <= 12 => {
                let (bytes, rest) = fifo.split_at(data.len());
                data.copy_from_slice(bytes);
                fifo = rest;
                0
            }
            _ => return Err(sdio::Error::Protocol),
        })
    };
    let mut card = sdio::Card::probe(&mut host, 4).ok()?;
    assert_eq!(card.inventory().err(), Some(sdio::Error::Protocol));
    let inventory = card.inventory().ok()?;
    let [common, f1, f2] = inventory.functions() else {
        return None;
    };
    // NetBSD bwfm_sdio_match consumes F1's manufacturer/product and accepts
    // it once when F2 exists. The C driver does not match on F0's product.
    assert_eq!(card.function_count(), 2);
    assert_eq!(common.cis.manfid, Some((0x02d0, 0x4345)));
    assert_eq!(
        (f1.number, f1.interface, f1.cis.manfid),
        (1, 0x28, Some((0x02d0, 0xa9a6)))
    );
    assert_eq!((f2.number, f2.interface, f2.cis.manfid), (2, 0, None));
    raven_rt::console_println!("pi4-radio: SDMMC donor attach inventory and CMD52 errors passed");
    card.set_block_size(1, 64).ok()?;
    if card.set_block_size(2, 512) != Err(sdio::Error::Timeout)
        || card.direct(0, 2, None).ok()? != 4
        || card.direct(0, 0x110, None).ok()? != 64
        || card.direct(0, 0x111, None).ok()? != 0
        || card.direct(0, 0x210, None).ok()? != 0
        || card.direct(0, 0x211, None).ok()? != 0
    {
        return None;
    }
    card.set_block_size(2, 512).ok()?;
    if card.enable_function(1, 4) != Err(sdio::Error::Protocol)
        || card.direct(0, 2, None).ok()? != 4
        || card.direct(0, 0x110, None).ok()? != 64
        || card.direct(0, 0x211, None).ok()? != 2
        || card.transfer(1, 0, false, false, &mut [0; 4]) != Err(sdio::Error::Range)
    {
        return None;
    }
    card.enable_function(1, 4).ok()?;
    raven_rt::console_println!("pi4-radio: SDMMC split setup rollback passed");
    let mut bulk = [0xff; 66 * 64 + 12];
    card.transfer(1, 0x100, true, false, &mut bulk).ok()?;
    assert!(bulk[..4096].iter().all(|&byte| byte == 1));
    assert!(bulk[4096..4224].iter().all(|&byte| byte == 2));
    assert!(bulk[4224..].iter().all(|&byte| byte == 3));
    raven_rt::console_println!("pi4-radio: SDMMC region split and tail passed");
    let (chip, revision) = card
        .bwfm_chip(|us| raven_rt::nanosleep(u64::from(us) * 1000).map_err(|_| sdio::Error::Timeout))
        .ok()?;
    raven_pi4::radio::wifi_firmware(chip, revision, "raspberrypi,4-model-b")?;
    card.disable_function(2).ok()?;
    assert_eq!(card.direct(0, 2, None).ok()? & 6, 2);
    #[cfg(feature = "firmware")]
    if let Some((image, check, mailbox)) = upload {
        let delay =
            |us| raven_rt::nanosleep(u64::from(us) * 1000).map_err(|_| sdio::Error::Timeout);
        if mailbox.is_some() {
            match card.boot_wifi(
                image,
                4,
                || check().map_err(|_| sdio::Error::Timeout),
                delay,
            ) {
                Ok((bus, _control)) => {
                    assert_eq!(bus.credits(), 1);
                    assert_eq!(card.direct(0, 2, None).ok()? & 6, 6);
                    assert!(clm.finished());
                    return Some(CardProbe::Booted);
                }
                Err(sdio::Error::RecoveryRequired) => {
                    assert_eq!(card.direct(0, 2, None), Err(sdio::Error::RecoveryRequired));
                    return Some(CardProbe::Retired);
                }
                Err(e) => {
                    raven_rt::console_println!("pi4-radio: SDIO boot {e:?}");
                    return None;
                }
            }
        }
        let (staged, sdiod) = card
            .stage_wifi(image, || check().map_err(|_| sdio::Error::Timeout), delay)
            .inspect_err(|e| raven_rt::console_println!("pi4-radio: staging {e:?}"))
            .ok()?;
        assert_eq!(sdiod, 0x18003000);
        assert_ne!(staged.vector(), 0);
        card.release(2).ok()?;
        card.release(1).ok()?;
        assert_eq!((clock, ioex, fbr, fbr2), (0, 4, [0, 1], [0, 0]));
        return Some(CardProbe::Staged);
    }
    card.enable_function(2, 4).ok()?;
    let mut bus = sdio::Sdpcm::start(4, |offset, _| {
        Ok(if offset == 0x20 { 128 } else { 0x40008 })
    })
    .ok()?;
    bus.send_control(&[1, 2], &mut [0; 16], |packet| {
        if packet[4] == 0 && packet[7] == 12 {
            let mut tx = [0; 16];
            tx.copy_from_slice(packet);
            card.frame_fifo(true, &mut tx)
        } else {
            Err(sdio::Error::Protocol)
        }
    })
    .ok()?;
    if bus
        .receive_fifo(&mut [0; 16], |dst| card.frame_fifo(false, dst))
        .ok()?
        != Some((0, &[9][..]))
    {
        return None;
    }
    card.release(2).ok()?;
    card.release(1).ok()?;
    if clock != 0
        || ioex != 4
        || fbr != [0, 1]
        || fbr2 != [0, 0]
        || !fifo.is_empty()
        || bus.credits() != 2
    {
        return None;
    }
    raven_rt::console_println!("pi4-radio: simulated SDIO CIS CMD52 CMD53 passed");
    Some(CardProbe::Frames(bus))
}

fn exercise_network(mode: Option<&str>, mut bus: sdio::Sdpcm) -> Option<()> {
    controllers::station(&mut bus).ok()?;
    raven_rt::console_println!("pi4-radio: simulated BCDC controls EAPOL and reconnect passed");
    let client = Client::new();
    let file = client.open("net:", 3).ok()?;
    for _ in 0..300 {
        let mut wired = false;
        let mut wlan = false;
        for (name, addr, mac) in [("eth0", [10, 0, 2, 15], 1), ("wlan0", [10, 0, 3, 15], 2)] {
            let mut input = [0; 128];
            let mut output = [0; 512];
            let len = IfaceRequest::Get {
                name: raven_proto_net::IfName::new(name)?,
            }
            .encode(&mut input)
            .ok()?;
            let n = client.call(file, &input[..len], &mut output).ok()?;
            if let Ok(IfaceResponse::Iface(info)) = IfaceResponse::decode(&output[..n])
                && info.addr == addr
                && info.mac == [2, 0, 0, 0, 0, mac]
            {
                if mac == 1 {
                    wired = true;
                } else {
                    wlan = true;
                }
            }
        }
        if mode == Some("wlan") && wlan {
            if wired {
                return None;
            }
            automatic_dns(3)?;
            echo_gateway(3)?;
            raven_rt::console_println!("pi4-radio: WLAN only DHCP and ICMP passed");
            let quit = client.open("wlan:quit", 2).ok()?;
            if client.write(quit, 0, b"1").ok()? != 1 {
                return None;
            }
            let _ = client.close(quit);
            // Keep the original net: handle open across the driver restart.
            let mut input = [0; 128];
            let mut output = [0; 512];
            let len = IfaceRequest::Get {
                name: raven_proto_net::IfName::new("wlan0")?,
            }
            .encode(&mut input)
            .ok()?;
            let mut restored = false;
            for _ in 0..100 {
                let _ = raven_rt::nanosleep(100_000_000);
                let n = client.call(file, &input[..len], &mut output).ok()?;
                if let Ok(IfaceResponse::Iface(info)) = IfaceResponse::decode(&output[..n])
                    && info.flags & raven_proto_net::IF_LINK_UP != 0
                    && info.addr == [10, 0, 3, 15]
                    && echo_gateway(3).is_some()
                {
                    restored = true;
                    break;
                }
            }
            if !restored {
                return None;
            }
            automatic_dns(3)?;
            raven_rt::console_println!("pi4-radio: WLAN restart DNS and ICMP passed");
            let _ = client.close(file);
            return Some(());
        }
        if wired && wlan {
            raven_rt::console_println!("pi4-radio: eth0 10.0.2.15 wlan0 10.0.3.15");
            if mode == Some("passive") {
                return passive::run(&client, file);
            }
            if mode == Some("linux") {
                let _ = client.close(file);
                return linux_peer();
            }
            let mut input = [0; 128];
            let mut output = [0; 512];
            for (up, subnet) in [(true, 2), (false, 3), (true, 2)] {
                let len = IfaceRequest::SetState {
                    name: raven_proto_net::IfName::new("eth0")?,
                    up,
                }
                .encode(&mut input)
                .ok()?;
                let n = client.call(file, &input[..len], &mut output).ok()?;
                if !matches!(IfaceResponse::decode(&output[..n]), Ok(IfaceResponse::Ok)) {
                    return None;
                }
                automatic_dns(subnet)?;
                echo_gateway(subnet)?;
            }
            raven_rt::console_println!("pi4-radio: wired WLAN wired DNS and ICMP passed");
            let _ = client.close(file);
            return Some(());
        }
        let _ = raven_rt::nanosleep(100_000_000);
    }
    None
}

fn automatic_dns(subnet: u8) -> Option<()> {
    let client = Client::new();
    let file = client.open("net:", 3).ok()?;
    let mut input = [0; 128];
    let mut output = [0; 512];
    let len = IfaceRequest::DhcpLease {
        name: raven_proto_net::IfName::new("auto")?,
    }
    .encode(&mut input)
    .ok()?;
    let n = client.call(file, &input[..len], &mut output).ok()?;
    let _ = client.close(file);
    let IfaceResponse::DhcpLease(lease) = IfaceResponse::decode(&output[..n]).ok()? else {
        return None;
    };
    (lease.addr == [10, 0, subnet, 15] && lease.dns.contains(&[10, 0, subnet, 3])).then_some(())
}

fn linux_peer() -> Option<()> {
    use raven_proto_net::socket::{Call, Endpoint};
    let client = Client::new();
    for port in [80, 443] {
        let fd = client.open("net:mptcp", 3).ok()?;
        let mut input = [0; 128];
        let mut output = [0; 128];
        let len = SocketRequest::Call(Call::Connect(Endpoint {
            ip: [10, 0, 2, 2],
            port,
        }))
        .encode(&mut input)
        .ok()?;
        let n = client.call(fd, &input[..len], &mut output).ok()?;
        let reply = Response::decode(&output[..n]).ok()?;
        if !matches!(reply, Response::Ok) {
            raven_rt::console_println!("pi4-radio: connect {:?}", reply);
            return None;
        }
        let exchange = |text: &[u8]| {
            let mut sent = 0;
            let mut got = 0;
            let mut buf = [0; 4096];
            for _ in 0..800 {
                let _ = raven_rt::nanosleep(20_000_000);
                if sent < text.len() {
                    if let Ok(n) = client.write(fd, 0, &text[sent..]) {
                        sent += n;
                    }
                } else if let Ok(n) = client.read(fd, 0, &mut buf[got..]) {
                    got += n;
                    if got >= text.len() {
                        return (&buf[..got] == text).then_some(());
                    }
                }
            }
            raven_rt::console_println!("pi4-radio: echo timeout port={port} sent={sent} got={got}");
            None
        };
        let wait = |count, active| passive::wait_paths(&client, fd, count, active);
        if port == 80 {
            exchange(b"plain")?;
            wait(0, 0)?;
            raven_rt::console_println!("pi4-radio: Linux TCP fallback passed");
        } else {
            exchange(b"primary")?;
            wait(2, 0)?;
            raven_rt::console_println!("pi4-radio: Linux joined");
            wait(2, 1)?;
            exchange(b"backup")?;
            raven_rt::console_println!("pi4-radio: Linux backup echo");
            wait(2, 0)?;
            exchange(b"restored")?;
            raven_rt::console_println!("pi4-radio: Linux recovery echo");
            let control = client.open("net:", 3).ok()?;
            for up in [false, true] {
                passive::wait_link(&client, control, "wlan0", up)?;
                if !up {
                    exchange(b"wired-only")?;
                    raven_rt::console_println!("pi4-radio: Linux wired only");
                }
            }
            let _ = client.close(control);
            let add = [1, 0, 4, 0, 12, 0, 2, 1, 0, 0, 10, 0, 3, 15, 0, 0, 0, 0];
            if client.call(fd, &add, &mut output).ok()? != 2 || output[..2] != [0, 0] {
                return None;
            }
            let mut payload = [0; 4096];
            for (i, b) in payload.iter_mut().enumerate() {
                *b = b'A' + ((i * 7 + i / 127) % 26) as u8;
            }
            exchange(&payload)?;
            raven_rt::console_println!("pi4-radio: Linux aggregation 4096 bytes");
        }
        let _ = client.close(fd);
    }
    Some(())
}

fn echo_gateway(subnet: u8) -> Option<()> {
    let client = Client::new();
    let path = if subnet == 2 {
        "net:icmp/10.0.2.2"
    } else {
        "net:icmp/10.0.3.2"
    };
    let fd = client.open(path, 3).ok()?;
    let mut input = [0; 128];
    let mut output = [0; 128];
    let seq = u16::from(subnet);
    let len = SocketRequest::IcmpEcho {
        id: 27,
        seq,
        timeout_ms: 3000,
        data: b"route",
    }
    .encode(&mut input)
    .ok()?;
    let n = client.call(fd, &input[..len], &mut output).ok()?;
    if !matches!(Response::decode(&output[..n]), Ok(Response::Ok)) {
        return None;
    }
    let len = SocketRequest::Read { len: 16 }.encode(&mut input).ok()?;
    for _ in 0..150 {
        let _ = raven_rt::nanosleep(20_000_000);
        let n = client.call(fd, &input[..len], &mut output).ok()?;
        if n >= 22
            && let Ok(Response::Icmp {
                source,
                seq: received,
                ..
            }) = Response::decode(&output[..22])
        {
            let _ = client.close(fd);
            return (source.ip == [10, 0, subnet, 2]
                && received == seq
                && &output[22..n] == b"route")
                .then_some(());
        }
    }
    None
}
