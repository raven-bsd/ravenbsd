// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Linux initiates MP_CAPABLE and MP_JOIN. Keep the same accepted handle
//! for every carrier transition and verify the bytes at both endpoints.
extern crate alloc;
use alloc::format;
use raven_abi::{errno::Errno, types::Handle};
use raven_proto_net::socket::{Call, Endpoint, Response, SocketRequest};
use raven_proto_net::{IF_LINK_UP, IfName, IfaceRequest, IfaceResponse};
use raven_rt::{console_println, nanosleep};
use raven_scheme::Client;

pub fn wait_paths(c: &Client, fd: Handle, count: u32, active: u32) -> Option<()> {
    let mut info = [0; 16];
    for _ in 0..600 {
        let _ = nanosleep(20_000_000);
        if c.call(fd, &[1, 0, 4, 0, 15, 0], &mut info).ok()? == 16
            && info[0] == 8
            && info[4] == u8::from(count != 0)
            && info[8..12] == count.to_le_bytes()
            && info[12..16] == active.to_le_bytes()
        {
            return Some(());
        }
    }
    console_println!("pi4-radio: waiting for {count}/{active}, info {:?}", info);
    None
}

pub fn wait_link(c: &Client, file: Handle, name: &str, up: bool) -> Option<()> {
    let mut input = [0; 128];
    let mut output = [0; 512];
    let len = IfaceRequest::Get {
        name: IfName::new(name)?,
    }
    .encode(&mut input)
    .ok()?;
    for _ in 0..400 {
        let _ = nanosleep(20_000_000);
        let n = c.call(file, &input[..len], &mut output).ok()?;
        if let Ok(IfaceResponse::Iface(info)) = IfaceResponse::decode(&output[..n])
            && (info.flags & IF_LINK_UP != 0) == up
        {
            return Some(());
        }
    }
    console_println!("pi4-radio: waiting for {name} up={up}");
    None
}

fn transfer(c: &Client, fd: Handle, bytes: &mut [u8], send: bool) -> Option<()> {
    let mut offset = 0;
    for _ in 0..1500 {
        let result = if send {
            c.write(fd, 0, &bytes[offset..])
        } else {
            c.read(fd, 0, &mut bytes[offset..])
        };
        match result {
            Ok(0) => break,
            Ok(n) => {
                offset += n;
                if offset == bytes.len() {
                    return Some(());
                }
            }
            Err(Errno::EAGAIN) => {
                let _ = nanosleep(5_000_000);
            }
            Err(e) => {
                console_println!("pi4-radio: passive IO error {:?}", e);
                break;
            }
        }
    }
    console_println!("pi4-radio: passive IO send={send} offset={offset}");
    None
}

fn exchange(c: &Client, fd: Handle, stage: usize) -> Option<()> {
    for block in (stage * 4)..(stage * 4 + 4) {
        let mut bytes = [0; 4096];
        let pattern = |j| (block * 37 + j * 7 + j / 127) as u8;
        for (j, b) in bytes.iter_mut().enumerate() {
            *b = pattern(j);
        }
        transfer(c, fd, &mut bytes, true)?;
        bytes.fill(0);
        transfer(c, fd, &mut bytes, false)?;
        if bytes.iter().enumerate().any(|(j, &b)| b != pattern(j)) {
            return None;
        }
    }
    Some(())
}

pub fn run(c: &Client, control: Handle) -> Option<()> {
    let listener = c.open("net:mptcp", 3).ok()?;
    let call = |op| {
        let mut input = [0; 128];
        let mut output = [0; 128];
        let len = SocketRequest::Call(op).encode(&mut input).ok()?;
        let n = c.call(listener, &input[..len], &mut output).ok()?;
        Response::decode(&output[..n]).ok()
    };
    if call(Call::Bind(Endpoint {
        ip: [0; 4],
        port: 8443,
    }))? != Response::Ok
        || call(Call::Listen { backlog: 4 })? != Response::Ok
    {
        return None;
    }
    console_println!("pi4-radio: passive listening");
    let mut accepted = None;
    for _ in 0..1000 {
        match call(Call::Accept)? {
            Response::Socket { id } => {
                accepted = Some(c.open(&format!("net:accept/{id}"), 3).ok()?);
                break;
            }
            Response::Err(Errno::EAGAIN) => {
                let _ = nanosleep(20_000_000);
            }
            _ => return None,
        }
    }
    let fd = accepted?;
    console_println!("pi4-radio: passive accepted once");
    wait_paths(c, fd, 1, 0)?;
    let mut start = *b"J";
    transfer(c, fd, &mut start, true)?;
    wait_paths(c, fd, 2, 0)?;
    let mut flows = [0; 36];
    if c.call(fd, &[1, 0, 4, 0, 16, 0], &mut flows).ok()? != 36 || flows[0] != 9 {
        return None;
    }
    for (i, row) in flows[4..].chunks_exact(16).enumerate() {
        let subnet = 2 + i as u8;
        if row[0] != i as u8
            || row[4..8] != [10, 0, subnet, 15]
            || row[8..12] != [10, 0, subnet, 2]
            || row[12..14] != 8443u16.to_be_bytes()
        {
            return None;
        }
    }
    console_println!("pi4-radio: passive Linux MP_JOIN confirmed");
    for cycle in 0..3 {
        for (i, (label, iface, up, active)) in [
            ("joined", "eth0", false, 1),
            ("backup", "eth0", true, 0),
            ("restored", "wlan0", false, 0),
            ("wired", "wlan0", true, 0),
        ]
        .into_iter()
        .enumerate()
        {
            console_println!("pi4-radio: passive {cycle} {label}");
            wait_link(c, control, iface, up)?;
            wait_paths(c, fd, 2, active)?;
            console_println!("pi4-radio: carrier {cycle} {iface} up={up} active={active}");
            exchange(c, fd, cycle * 4 + i)?;
            if call(Call::Accept)? != Response::Err(Errno::EAGAIN) {
                return None;
            }
        }
    }
    let mut end = [0; 4];
    transfer(c, fd, &mut end, false)?;
    if &end != b"done" {
        return None;
    }
    wait_paths(c, fd, 2, 0)?;
    for file in [fd, listener, control] {
        c.close(file).ok()?;
    }
    console_println!("pi4-radio: passive 3 cycles 196608 bytes verified");
    Some(())
}
