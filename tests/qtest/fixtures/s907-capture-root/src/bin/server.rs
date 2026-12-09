// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S907 fixture server: answers one-byte reads, writes and calls over the `s907` scheme.

#![no_std]
#![no_main]

use raven_ipc::protocol::{Opcode, PACKET_SIZE};
use raven_rt::entry;
use raven_rt::println;
use raven_s907_capture_root::{decode_packet, encode_packet, fill, recv, scheme_register, send};

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    if scheme_register("s907").is_err() {
        println!("s907: server register failed");
        return 1;
    }
    println!("s907: server ready");
    let mut packet_bytes = [0u8; PACKET_SIZE];
    loop {
        let request = match recv(&mut packet_bytes) {
            Ok(handle) => handle,
            Err(_) => continue,
        };
        let mut reply = match decode_packet(&packet_bytes) {
            Ok(packet) => packet,
            Err(_) => continue,
        };
        reply.status = 0;
        match reply.opcode {
            value if value == Opcode::Open.as_u16() => {}
            value if value == Opcode::Read.as_u16() => {
                let len = usize::try_from(reply.buffer_len).unwrap_or(usize::MAX);
                // SAFETY: the kernel mapped the capture span writable for this read request.
                unsafe { fill(reply.buffer_addr as usize, len, 0x5a) };
                reply.buffer_len = len as u64;
            }
            value if value == Opcode::Write.as_u16() => {
                // The input capture is a snapshot; acknowledge the requested length.
            }
            value if value == Opcode::Call.as_u16() => {
                let len = usize::try_from(reply.response_len).unwrap_or(usize::MAX);
                // SAFETY: the kernel mapped the response capture span writable.
                unsafe { fill(reply.response_addr as usize, len, 0x5a) };
                reply.buffer_len = reply.response_len;
            }
            _ => {}
        }
        let Ok(bytes) = encode_packet(&reply) else {
            continue;
        };
        let _ = send(request, &bytes);
    }
}
