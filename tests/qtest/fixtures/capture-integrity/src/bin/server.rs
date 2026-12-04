// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S788 capture-integrity hostile server: reads the whole capture span, not only the
//! requested range, and records what the kernel exposed.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_capture_integrity::{
    PAGE, all_equal, decode_packet, encode_packet, fill, nanosleep, pattern_fill, recv,
    scheme_register, send,
};
use raven_ipc::protocol::{Opcode, PACKET_SIZE, SchemePacket};
use raven_rt::entry;
use raven_rt::println;

entry!(main);

const MODE_PING: u64 = 0;
const MODE_INPUT: u64 = 1;
const MODE_OUTPUT: u64 = 2;
const MODE_SHORT: u64 = 3;
const MODE_ZERO: u64 = 4;
const MODE_ERROR: u64 = 5;
const MODE_OVERSIZE: u64 = 6;
const MODE_DELAY_READ: u64 = 7;
const MODE_DELAY_WRITE: u64 = 8;
const MODE_CALL: u64 = 9;
const MODE_HOLD: u64 = 10;
const MODE_PAUSE: u64 = 11;
const MODE_BARRIER: u64 = 12;
const MODE_ACK: u64 = 13;
const MODE_GO: u64 = 14;

fn mode_for_path(path: &[u8]) -> u64 {
    match path {
        b"ping" => MODE_PING,
        b"input" => MODE_INPUT,
        b"output" => MODE_OUTPUT,
        b"short" => MODE_SHORT,
        b"zero" => MODE_ZERO,
        b"error" => MODE_ERROR,
        b"oversize" => MODE_OVERSIZE,
        b"delay-read" => MODE_DELAY_READ,
        b"delay-write" => MODE_DELAY_WRITE,
        b"call" => MODE_CALL,
        b"hold" => MODE_HOLD,
        b"pause" => MODE_PAUSE,
        b"barrier" => MODE_BARRIER,
        b"ack" => MODE_ACK,
        b"go" => MODE_GO,
        _ => MODE_PING,
    }
}

/// Pages the kernel maps for a request starting `offset` bytes into the first page.
fn span(offset: usize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let end = offset.saturating_add(len);
    end.saturating_add(PAGE - 1) / PAGE * PAGE
}

fn base_of(address: usize) -> (usize, usize) {
    let offset = address & (PAGE - 1);
    (address.saturating_sub(offset), offset)
}

/// The server deliberately reads the whole span: every byte outside the requested window
/// must be zero, and every requested byte must be the client's pattern.
fn check_input(base: usize, offset: usize, len: usize) -> bool {
    let span = span(offset, len);
    let mut index = 0usize;
    while index < span {
        // SAFETY: the kernel mapped the whole span readable at `base` for this request.
        let value = unsafe { *(base as *const u8).add(index) };
        let expected = if index >= offset && index < offset + len {
            ((index - offset) as u8) ^ 0x5a
        } else {
            0
        };
        if value != expected {
            println!(
                "ci: input mismatch at {} value={:#x} expected={:#x} offset={} len={}",
                index, value, expected, offset, len
            );
            return false;
        }
        index = index.saturating_add(1);
    }
    true
}

fn zero_span(base: usize, span: usize) -> bool {
    // SAFETY: the kernel mapped the whole span readable at `base` for this request.
    unsafe { all_equal(base, span, 0) }
}

fn main(_args: raven_rt::Args) -> i32 {
    if scheme_register("ci").is_err() {
        println!("ci: register failed");
        return 1;
    }
    println!("ci: server ready");
    let mut packet_bytes = [0u8; PACKET_SIZE];
    let mut held: Option<(raven_abi::types::Handle, SchemePacket)> = None;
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
        let mode = reply.server_cookie;
        let mut bad = false;
        match reply.opcode {
            value if value == Opcode::Open.as_u16() => {
                reply.server_cookie = mode_for_path(reply.path_bytes());
            }
            value if value == Opcode::Read.as_u16() => {
                let len = usize::try_from(reply.buffer_len).unwrap_or(usize::MAX);
                let (base, offset) = base_of(reply.buffer_addr as usize);
                let pages = span(offset, len);
                if !zero_span(base, pages) {
                    bad = true;
                } else {
                    match mode {
                        MODE_OUTPUT => {
                            // SAFETY: the capture span is writable for this read request.
                            unsafe { fill(base + offset, len, 0x5a) };
                            reply.buffer_len = len as u64;
                        }
                        MODE_SHORT => {
                            // Write the whole span, but report a short prefix: the kernel must
                            // copy back only the validated length.
                            // SAFETY: the capture span is writable for this read request.
                            unsafe { fill(base, pages, 0xa5) };
                            let short = if len > 1 { len / 2 } else { 0 };
                            reply.buffer_len = short as u64;
                        }
                        MODE_ZERO => {
                            // SAFETY: the capture span is writable for this read request.
                            unsafe { fill(base, pages, 0xa5) };
                            reply.buffer_len = 0;
                        }
                        MODE_ERROR => {
                            // SAFETY: the capture span is writable for this read request.
                            unsafe { fill(base, pages, 0xa5) };
                            reply.status = i32::from(Errno::EIO.0);
                            reply.buffer_len = len as u64;
                        }
                        MODE_OVERSIZE => {
                            // SAFETY: the capture span is writable for this read request.
                            unsafe { fill(base, pages, 0xa5) };
                            reply.buffer_len = len.saturating_add(1) as u64;
                        }
                        MODE_BARRIER => {
                            // Hold the read for the deterministic unmap barrier: the client's
                            // worker unmaps its buffer after the ack and before the go.
                            held = Some((request, reply));
                            continue;
                        }
                        MODE_DELAY_READ | MODE_HOLD => {
                            // The death row races this reply against the client kill.
                            let _ = nanosleep(if mode == MODE_HOLD {
                                50_000_000
                            } else {
                                150_000_000
                            });
                            // SAFETY: the capture span is writable for this read request.
                            unsafe { fill(base + offset, len, 0x55) };
                            reply.buffer_len = len as u64;
                        }
                        _ => bad = true,
                    }
                }
            }
            value if value == Opcode::Write.as_u16() => {
                let len = usize::try_from(reply.buffer_len).unwrap_or(usize::MAX);
                let (base, offset) = base_of(reply.buffer_addr as usize);
                if mode == MODE_DELAY_WRITE {
                    let _ = nanosleep(150_000_000);
                }
                if mode == MODE_DELAY_WRITE || mode == MODE_INPUT {
                    if check_input(base, offset, len) {
                        reply.buffer_len = len as u64;
                    } else {
                        bad = true;
                    }
                } else {
                    bad = true;
                }
            }
            value if value == Opcode::Call.as_u16() => {
                let request_len = usize::try_from(reply.buffer_len).unwrap_or(usize::MAX);
                let (request_base, request_offset) = base_of(reply.buffer_addr as usize);
                let response_len = usize::try_from(reply.response_len).unwrap_or(usize::MAX);
                let (response_base, response_offset) = base_of(reply.response_addr as usize);
                let response_span = span(response_offset, response_len);
                match mode {
                    MODE_CALL => {
                        if !check_input(request_base, request_offset, request_len)
                            || !zero_span(response_base, response_span)
                        {
                            bad = true;
                        } else {
                            let length = request_len.min(response_len);
                            // SAFETY: the response capture span is writable.
                            unsafe { pattern_fill(response_base + response_offset, length, 0x5a) };
                            reply.buffer_len = length as u64;
                        }
                    }
                    MODE_ACK => {
                        let ready = held.is_some();
                        if !zero_span(response_base, response_span) {
                            bad = true;
                        } else {
                            // SAFETY: the response capture span is writable.
                            unsafe { fill(response_base + response_offset, 1, u8::from(ready)) };
                            reply.buffer_len = 1;
                        }
                    }
                    MODE_GO => {
                        if let Some((held_request, mut held_reply)) = held.take() {
                            let hlen =
                                usize::try_from(held_reply.buffer_len).unwrap_or(usize::MAX);
                            let (hbase, hoff) = base_of(held_reply.buffer_addr as usize);
                            if !zero_span(hbase, span(hoff, hlen)) {
                                held_reply.status = i32::from(Errno::EPROTO.0);
                            } else {
                                // SAFETY: the held read capture span is writable.
                                unsafe { fill(hbase + hoff, hlen, 0x55) };
                                held_reply.buffer_len = hlen as u64;
                            }
                            if let Ok(bytes) = encode_packet(&held_reply) {
                                let _ = send(held_request, &bytes);
                            }
                            reply.buffer_len = 1;
                        } else {
                            reply.buffer_len = 0;
                        }
                    }
                    MODE_PAUSE => {
                        let _ = nanosleep(200_000_000);
                        reply.buffer_len = 0;
                    }
                    MODE_PING => reply.buffer_len = 0,
                    _ => bad = true,
                }
            }
            value if value == Opcode::Close.as_u16() || value == Opcode::Dup.as_u16() => {}
            _ => reply.status = i32::from(Errno::EPROTO.0),
        }
        if bad {
            reply.status = i32::from(Errno::EPROTO.0);
            println!("ci: server saw a bad capture");
        }
        if let Ok(bytes) = encode_packet(&reply) {
            let _ = send(request, &bytes);
        }
    }
}
