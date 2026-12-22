// SPDX-License-Identifier: BSD-3-Clause
//! Two real virtio rings and deterministic controller transports in one guest.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]

use raven_pi4::{bluetooth, radio::H4, sdio};
use raven_proto_net::socket::{Response, SocketRequest};
use raven_proto_net::{IfaceRequest, IfaceResponse};
use raven_rt::entry;
use raven_scheme::Client;

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    if exercise(args.get(1) == Some("wlan")).is_none() {
        raven_rt::console_println!("pi4-radio: failed");
        return 1;
    }
    raven_rt::console_println!("pi4-radio: ok");
    0
}

fn exercise(wlan_only: bool) -> Option<()> {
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
        let mut event = [4, 14, 4, 1, frame[1], frame[2], 0, b'Q', 0];
        if steps == 1 {
            event[2] = 6;
        }
        steps += 1;
        let mut decoder = H4::<32>::default();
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
    bluetooth::scan_le(&mut uart, false).ok()?;
    if steps != 9 {
        return None;
    }
    raven_rt::console_println!("pi4-radio: simulated H4 reset patch LE scan passed");
    let mut host = |cmd: raven_pi4::EncodedCommand, data: &mut [u8]| {
        Ok(match cmd.command >> 8 {
            5 => 0xa0ff8000,
            3 => 0x12340000,
            7 => 0,
            52 => match (cmd.argument >> 9) & 0x1ffff {
                3 => 2,
                9 => 0x40,
                0x40 => 0x20,
                0x41 => 4,
                0x42 => 0xd0,
                0x43 => 2,
                0x44 => 0x45,
                0x45 => 0x43,
                _ => 0,
            },
            53 if cmd.argument == 0x1500_0004 && data.len() == 4 => {
                data.copy_from_slice(&0x00064345u32.to_le_bytes());
                0
            }
            _ => return Err(sdio::Error::Protocol),
        })
    };
    let mut card = sdio::Card::probe(&mut host, 4).ok()?;
    card.enable(1, 64, 4).ok()?;
    let (chip, revision) = card.bwfm_chip().ok()?;
    raven_pi4::radio::wifi_firmware(chip, revision, "raspberrypi,4-model-b")?;
    raven_rt::console_println!("pi4-radio: simulated SDIO CIS CMD52 CMD53 passed");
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
        if wlan_only && wlan {
            if wired {
                return None;
            }
            echo_gateway(3)?;
            raven_rt::console_println!("pi4-radio: WLAN only DHCP and ICMP passed");
            let _ = client.close(file);
            return Some(());
        }
        if wired && wlan {
            raven_rt::console_println!("pi4-radio: eth0 10.0.2.15 wlan0 10.0.3.15");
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
                let len = IfaceRequest::DhcpLease {
                    name: raven_proto_net::IfName::new("auto")?,
                }
                .encode(&mut input)
                .ok()?;
                let n = client.call(file, &input[..len], &mut output).ok()?;
                let Ok(IfaceResponse::DhcpLease(lease)) = IfaceResponse::decode(&output[..n])
                else {
                    return None;
                };
                if lease.addr != [10, 0, subnet, 15] || !lease.dns.contains(&[10, 0, subnet, 3]) {
                    return None;
                }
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
