// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S928 fixture server: fills every requested READ buffer over the `s928` scheme.

#![no_std]
#![no_main]

use raven_ipc::protocol::{Opcode, PACKET_SIZE};
use raven_rt::entry;
use raven_rt::println;
use raven_s928_capture_pin_identity::{decode_packet, encode_packet, fill, recv, scheme_register, send};

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    if scheme_register("s928").is_err() {
        println!("s928: server register failed");
        return 1;
    }
    println!("s928: server ready");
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
                unsafe { fill(reply.buffer_addr as usize, len, 0x77) };
                reply.buffer_len = len as u64;
            }
            _ => {}
        }
        let Ok(bytes) = encode_packet(&reply) else {
            continue;
        };
        let _ = send(request, &bytes);
    }
}
