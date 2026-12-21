// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S33 scheme server. It serves the normal echo paths and, on command, exercises the three
//! lifecycle defects under test: an invalid `RECV` destination, one-way accounting and reply
//! bounds that exceed the request's buffers.

#![no_std]
#![no_main]

extern crate alloc;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_ipc::protocol::{self, Attachment, Opcode, PACKET_SIZE, SchemePacket};
use raven_proto_fs::{FileMapRequest, S_IFREG, Stat};
use raven_rt::entry;
use raven_rt::println;
use raven_s33_ipc::{
    decode_packet, encode_packet, exit, nanosleep, recv, recv_raw, result, scheme_register, send,
    syscall2, syscall3,
};

entry!(main);

/// Server-side file mode, returned to clients as `server_cookie`.
const MODE_NORMAL: u64 = 1;
const MODE_BAD_WRITE: u64 = 2;
const MODE_BAD_CALL: u64 = 3;
const MODE_BAD_RECV: u64 = 4;
const MODE_LOOP: u64 = 5;
const MODE_BLOCK: u64 = 6;
const MODE_PAUSE: u64 = 7;
const MODE_ZERO_WRITE: u64 = 8;
const EXEC_SHORT: u64 = 9;
const EXEC_EOF: u64 = 10;
const EXEC_BAD_READ: u64 = 11;
const EXEC_ATTACHED_READ: u64 = 12;
const EXEC_BAD_STAT: u64 = 13;
const EXEC_BAD_MAP: u64 = 14;
const EXEC_QUEUED: u64 = 15;
const EXEC_INTERRUPT: u64 = 16;
const EXEC_DEATH: u64 = 17;
const RESUME: usize = 31; // SIGUSR2

extern "C" fn resume_signal(_signo: i32) {}

/// Deliberately non-canonical destination for the K2 scenario.
const BAD_ADDRESS: usize = 0xFFFF_FFFF_FFFF_F000;
/// Longest payload the server stores.
const PAYLOAD: usize = 64 * 1024;

fn mode_for_path(path: &[u8]) -> u64 {
    match path {
        b"normal" => MODE_NORMAL,
        b"bad-write" => MODE_BAD_WRITE,
        b"bad-call" => MODE_BAD_CALL,
        b"bad-recv" => MODE_BAD_RECV,
        b"loop" => MODE_LOOP,
        b"block" => MODE_BLOCK,
        b"pause" => MODE_PAUSE,
        b"zero-write" => MODE_ZERO_WRITE,
        b"exec-short" => EXEC_SHORT,
        b"exec-eof" => EXEC_EOF,
        b"exec-bad-read" => EXEC_BAD_READ,
        b"exec-attached-read" => EXEC_ATTACHED_READ,
        b"exec-bad-stat" => EXEC_BAD_STAT,
        b"exec-bad-map" => EXEC_BAD_MAP,
        b"exec-queued" => EXEC_QUEUED,
        b"exec-interrupt" => EXEC_INTERRUPT,
        b"exec-death" => EXEC_DEATH,
        _ => MODE_NORMAL,
    }
}

// One page with a short file tail and no runnable instructions. The client asks
// the normal exec loader to fail at stage H after preparing that tail.
fn elf_tail() -> [u8; 192] {
    let mut image = [0u8; 192];
    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    let machine = if cfg!(target_arch = "aarch64") {
        183
    } else {
        62
    };
    image[16..20].copy_from_slice(&[2, 0, machine, 0]); // ET_EXEC
    image[20..24].copy_from_slice(&1u32.to_le_bytes());
    image[24..32].copy_from_slice(&0x400080u64.to_le_bytes());
    image[32..40].copy_from_slice(&64u64.to_le_bytes());
    image[52..58].copy_from_slice(&[64, 0, 56, 0, 1, 0]);
    image[64..72].copy_from_slice(&[1, 0, 0, 0, 5, 0, 0, 0]); // PT_LOAD, RX
    image[80..88].copy_from_slice(&0x400000u64.to_le_bytes());
    image[96..104].copy_from_slice(&192u64.to_le_bytes());
    image[104..112].copy_from_slice(&4096u64.to_le_bytes());
    image[112..120].copy_from_slice(&4096u64.to_le_bytes());
    image
}

fn exec_grant(ctl: Handle, reply: &mut SchemePacket) -> Result<(Handle, u64), Errno> {
    let mode = reply.server_cookie;
    let map = FileMapRequest::decode(reply.data_bytes()).map_err(|_| Errno::EPROTO)?;
    let (grant, lease) = raven_scheme::provider::grant(
        ctl,
        map.shared(),
        mode,
        1,
        192,
        map.offset,
        map.len,
        map.prot,
    )?;
    reply.buffer_len = 8;
    reply.data_len = 0;
    reply.attach_count = 1;
    reply.attach[0] = Attachment {
        handle: grant.0,
        rights_mask: 0,
    };
    Ok((grant, lease.backing))
}

fn exec_read(reply: &mut SchemePacket, image: &[u8]) {
    let mode = reply.server_cookie;
    let offset = reply.offset as usize;
    let length = (reply.buffer_len as usize)
        .min(37)
        .min(image.len().saturating_sub(offset));
    if mode == EXEC_BAD_READ {
        reply.buffer_len = protocol::MAX_TRANSFER + 1;
        return;
    }
    if mode == EXEC_ATTACHED_READ {
        reply.buffer_len = 0;
        reply.attach_count = 1;
        return;
    }
    if mode == EXEC_EOF && offset != 0 {
        reply.buffer_len = 0;
        return;
    }
    if length != 0 {
        // SAFETY: this is the provider's live output capture, and length is bounded by both
        // the request capacity and the remaining fixture bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(
                image.as_ptr().add(offset),
                reply.buffer_addr as *mut u8,
                length,
            );
        }
    }
    reply.buffer_len = length as u64;
}

enum CallKind {
    Block,
    Pause,
    ArmBadRecv,
    Exact,
    Bad,
    ExecQuiesced,
    Plain,
}

fn call_kind(packet: &SchemePacket) -> CallKind {
    let length = usize::try_from(packet.buffer_len)
        .unwrap_or(usize::MAX)
        .min(protocol::MAX_DATA);
    if length == 0 {
        return CallKind::Plain;
    }
    let source = packet.buffer_addr as *const u8;
    // SAFETY: the kernel captured `buffer_len` readable bytes at `buffer_addr` in this address
    // space for the duration of the request; `length` is bounded by `MAX_DATA`.
    let request = unsafe { core::slice::from_raw_parts(source, length) };
    match request {
        b"block" => CallKind::Block,
        b"pause" => CallKind::Pause,
        b"arm" => CallKind::ArmBadRecv,
        b"exact" => CallKind::Exact,
        b"bad" => CallKind::Bad,
        b"exec-quiesced" => CallKind::ExecQuiesced,
        _ => CallKind::Plain,
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    let mask = 1u64 << (RESUME - 1);
    if raven_rt::sys::sigaction(
        RESUME as u32,
        &raven_abi::signal::SigAction {
            handler: resume_signal as *const () as usize,
            ..raven_abi::signal::SigAction::default()
        },
    )
    .is_err()
        || result(syscall3(0x88, 1, &mask as *const u64 as usize, 0)).is_err()
    {
        return 1;
    }
    let scheme = match scheme_register("s33") {
        Ok(handle) => handle,
        Err(error) => {
            println!("s33: register failed {}", error.0);
            return 1;
        }
    };
    let ctl = match raven_scheme::provider::register(scheme, true) {
        Ok(ctl) => ctl,
        Err(error) => {
            println!("s33: register failed {}", error.0);
            return 1;
        }
    };
    println!("s33: server ready");

    let mut data = alloc::vec![0u8; PAYLOAD];
    let mut stored = 0usize;
    let mut packet_bytes = [0u8; PACKET_SIZE];
    let image = elf_tail();
    let mut held = None;
    let mut exec_backings = [0; (EXEC_DEATH - EXEC_SHORT + 1) as usize];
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
        let mut die = false;
        let mut pause_after = false;
        let mut bad_recv_after = false;
        let mut grant = None;
        let mut hold_recv = false;
        match reply.opcode {
            value if value == Opcode::Open.as_u16() => {
                reply.server_cookie = mode_for_path(reply.path_bytes());
            }
            value if value == Opcode::Write.as_u16() => {
                let length = usize::try_from(reply.buffer_len)
                    .unwrap_or(usize::MAX)
                    .min(data.len());
                match mode {
                    MODE_BAD_WRITE => {
                        // K4: report one byte more than the client supplied.
                        reply.buffer_len = reply.buffer_len.saturating_add(1);
                    }
                    MODE_ZERO_WRITE => {
                        reply.buffer_len = 0;
                    }
                    _ => {
                        if length > 0 {
                            let source = reply.buffer_addr as *const u8;
                            // SAFETY: the kernel captured `buffer_len` bytes at `buffer_addr` in
                            // this address space for the duration of the request.
                            unsafe {
                                core::ptr::copy_nonoverlapping(source, data.as_mut_ptr(), length);
                            }
                        }
                        stored = length;
                        reply.buffer_len = length as u64;
                    }
                }
            }
            value if value == Opcode::Read.as_u16() => {
                if mode >= EXEC_SHORT {
                    if mode == EXEC_DEATH {
                        exit(0);
                    }
                    if mode == EXEC_INTERRUPT {
                        // Keep the output capture live until we receive the CANCEL notification.
                        held = Some((request, reply));
                        continue;
                    }
                    exec_read(&mut reply, &image);
                } else {
                    let length = usize::try_from(reply.buffer_len)
                        .unwrap_or(usize::MAX)
                        .min(stored);
                    if length > 0 {
                        let destination = reply.buffer_addr as *mut u8;
                        // SAFETY: the kernel captured `buffer_len` writable bytes at `buffer_addr`.
                        unsafe {
                            core::ptr::copy_nonoverlapping(data.as_ptr(), destination, length);
                        }
                    }
                    reply.buffer_len = length as u64;
                }
            }
            value if value == Opcode::Call.as_u16() && mode >= EXEC_SHORT => {
                if mode == EXEC_BAD_MAP {
                    reply.buffer_len = 8;
                    reply.data_len = 0;
                    reply.attach_count = 1;
                    reply.attach[0] = Attachment {
                        handle: scheme.0,
                        rights_mask: 0,
                    };
                } else {
                    match exec_grant(ctl, &mut reply) {
                        Ok((handle, backing)) => {
                            exec_backings[(mode - EXEC_SHORT) as usize] = backing;
                            grant = Some(handle);
                        }
                        Err(error) => {
                            println!("s33: grant failed {}", error.0);
                            return 1;
                        }
                    }
                }
            }
            value if value == Opcode::Call.as_u16() && reply.file_id == 0 => {
                // Deferred FILE_RELEASE for the synthetic inode has no storage to retire.
                reply.buffer_len = 0;
                reply.data_len = 0;
            }
            value if value == Opcode::Call.as_u16() => match call_kind(&reply) {
                CallKind::Block if mode == MODE_BLOCK => {
                    die = true;
                }
                CallKind::Pause if mode == MODE_PAUSE => {
                    reply.buffer_len = 0;
                    pause_after = true;
                }
                CallKind::ArmBadRecv if mode == MODE_BAD_RECV => {
                    reply.buffer_len = 0;
                    bad_recv_after = true;
                }
                CallKind::Exact => {
                    reply.buffer_len = reply.response_len;
                }
                CallKind::Bad if mode == MODE_BAD_CALL => {
                    // K4: report one byte more than the client's response capacity.
                    reply.buffer_len = reply.response_len.saturating_add(1);
                }
                CallKind::ExecQuiesced => {
                    if held.is_some()
                        || exec_backings
                            .iter()
                            .copied()
                            .filter(|id| *id != 0)
                            .any(|id| {
                                !matches!(
                                    raven_scheme::provider::check_write(ctl, id),
                                    Ok(()) | Err(Errno::ENOENT)
                                )
                            })
                    {
                        println!("s33: internal exec still owns a provider reference");
                        return 1;
                    }
                    println!("s33: internal text holds released");
                    reply.buffer_len = 0;
                }
                _ => {
                    reply.buffer_len = 0;
                }
            },
            value if value == Opcode::Close.as_u16() || value == Opcode::Dup.as_u16() => {}
            value if value == Opcode::Fstat.as_u16() => {
                if mode >= EXEC_SHORT {
                    let stat = Stat {
                        ino: mode,
                        size: image.len() as u64,
                        mode: S_IFREG | 0o755,
                        nlink: 1,
                        ..Stat::default()
                    };
                    if stat.encode(&mut reply.data).is_err() {
                        return 1;
                    }
                    reply.data_len = if mode == EXEC_BAD_STAT { 63 } else { 64 };
                    hold_recv = mode == EXEC_QUEUED;
                } else {
                    reply.data_len = 0;
                }
            }
            value if value == Opcode::Cancel.as_u16() => {
                if let Some((original, mut late)) = held.take() {
                    if late.request_id != reply.offset {
                        return 1;
                    }
                    exec_read(&mut late, &image);
                    let raw = encode_packet(&late).expect("late reply packet");
                    if send(original, &raw) != Err(Errno::EIO)
                        || send(original, &raw) != Err(Errno::EBADF)
                    {
                        println!("s33: late internal reply failed retirement");
                        return 1;
                    }
                    println!("s33: late internal reply retired");
                }
                reply.buffer_len = 0;
            }
            _ => {
                reply.status = i32::from(Errno::EPROTO.0);
            }
        }
        if die {
            // Receive without replying, then die: the kernel must fail the blocked client with
            // EIO when this process exits.
            let _ = nanosleep(50_000_000);
            exit(0);
        }
        match encode_packet(&reply) {
            Ok(bytes) => {
                if send(request, &bytes).is_err() {
                    println!("s33: server send rejected");
                }
            }
            Err(_) => {
                println!("s33: server encode failed");
            }
        }
        if let Some(handle) = grant {
            let _ = raven_scheme::provider::close_grant(handle);
        }
        if hold_recv {
            let mut record = [0u64; 3];
            // Hold after FSTAT so the first PREAD, and its capture, stay queued.
            if result(syscall2(0x4b, record.as_mut_ptr() as usize, 0)) != Ok(RESUME) {
                return 1;
            }
        }
        // K2: the invalid destination must fail the next request with EPROTO.
        if bad_recv_after && recv_raw(BAD_ADDRESS, PACKET_SIZE).is_ok() {
            println!("s33: bad recv unexpectedly delivered");
        }
        if pause_after {
            // Leave the next one-way request unprocessed while its client exits.
            let _ = nanosleep(200_000_000);
        }
    }
}
