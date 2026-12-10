// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S914 pager server: serves PageIn/PageOut for the shared generation page. The first writeback
//! is held and then failed (the generation a delayed waiter joined); every later writeback is
//! held and then succeeds (the retry that must not overwrite the joined result).

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights, memobj, prot};
use raven_ipc::protocol::{self, Attachment, Opcode, PACKET_SIZE, REPLY_HANDLE, SchemePacket};
use raven_pager::{PAGE_IN, PAGE_OUT, PagerPacket};
use raven_rt::entry;
use raven_rt::println;
use raven_s914_pager::{
    PAGE, encode_reply, map_object, memobj_create, nanosleep, pager_supply, recv, scheme_register,
    send, unmap,
};

entry!(main);

const STATS_WORDS: usize = 5;
const STATS_LEN: usize = STATS_WORDS * 8;
const STATS_COOKIE: u64 = 0x5339_3134_5354_4154;
/// Hold the first writeback long enough for the waiter process to join it.
const HOLD_JOINED_NS: u64 = 2_000_000_000;
/// Hold the retry so the waiter cannot observe it before it completes.
const HOLD_RETRY_NS: u64 = 1_000_000_000;

struct Objects {
    page: Handle,
    signal: Handle,
}

#[derive(Default)]
struct Stats {
    page_out: u64,
    failed: u64,
    succeeded: u64,
    first_word: u64,
    last_word: u64,
    stopping: bool,
}

fn main(_args: raven_rt::Args) -> i32 {
    if scheme_register("pager").is_err() {
        return 1;
    }
    let page = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 2,
    };
    let signal = match memobj_create(PAGE, 0) {
        Ok(object) => object,
        Err(_) => return 3,
    };
    let objects = Objects { page, signal };
    let mut stats = Stats::default();
    println!("s914: server ready");

    let mut bytes = [0u8; PACKET_SIZE];
    loop {
        let request = match recv(&mut bytes) {
            Ok(request) => request,
            Err(_) => continue,
        };
        let mut reply = match protocol::decode(&bytes) {
            Ok(packet) => packet,
            Err(_) => return 4,
        };
        reply.status = 0;
        if reply.opcode == Opcode::Open.as_u16() {
            handle_open(&mut reply, &objects);
        } else if reply.opcode == Opcode::Call.as_u16() {
            handle_call(&mut reply, &objects, &mut stats);
        } else if reply.opcode == Opcode::Close.as_u16() || reply.opcode == Opcode::Dup.as_u16() {
            // No server state to retire in this fixture.
        } else {
            reply.status = i32::from(Errno::EPROTO.0);
        }
        reply.data_len = 0;
        let response = match encode_reply(&reply) {
            Ok(response) => response,
            Err(_) => return 5,
        };
        if send(request, &response).is_err() {
            return 6;
        }
        if stats.stopping {
            println!("s914: server stop");
            return 0;
        }
    }
}

fn handle_open(reply: &mut SchemePacket, objects: &Objects) {
    match reply.path_bytes() {
        b"gen" => attach(reply, objects.page),
        b"signal" => attach(reply, objects.signal),
        b"stats" => reply.server_cookie = STATS_COOKIE,
        _ => reply.status = i32::from(Errno::ENOENT.0),
    }
}

fn attach(reply: &mut SchemePacket, object: Handle) {
    reply.flags |= REPLY_HANDLE;
    reply.attach_count = 1;
    reply.attach[0] = Attachment {
        handle: object.0,
        rights_mask: Rights::READ.union(Rights::WRITE).union(Rights::MAP).0,
    };
}

fn handle_call(reply: &mut SchemePacket, objects: &Objects, stats: &mut Stats) {
    if let Ok(packet) = PagerPacket::decode(reply.data_bytes()) {
        match packet.kind {
            PAGE_IN => page_in(reply, objects, stats, &packet),
            PAGE_OUT => page_out(reply, objects, stats, &packet),
            _ => reply.status = i32::from(Errno::EPROTO.0),
        }
        return;
    }
    let command = reply.buffer_len;
    let command_address = reply.buffer_addr;
    // A CALL reply reports its response length in `buffer_len`; the request length must not
    // survive into the reply, where it would exceed a zero-capacity response.
    reply.buffer_len = 0;
    if command != 0 && command_address != 0 {
        // SAFETY: the kernel captured `command` readable bytes at `command_address` in this
        // address space for the duration of the request.
        let bytes =
            unsafe { core::slice::from_raw_parts(command_address as *const u8, command as usize) };
        if bytes == b"stats" {
            write_stats(reply, stats);
            return;
        }
        if bytes == b"stop" {
            stats.stopping = true;
            return;
        }
    }
    reply.status = i32::from(Errno::EPROTO.0);
}

fn page_in(reply: &mut SchemePacket, objects: &Objects, _stats: &mut Stats, packet: &PagerPacket) {
    if packet.object != objects.page.0 {
        reply.status = i32::from(Errno::EPROTO.0);
        return;
    }
    let offset = match usize::try_from(packet.offset) {
        Ok(offset) => offset,
        Err(_) => {
            reply.status = i32::from(Errno::EINVAL.0);
            return;
        }
    };
    let buffer = [0u8; PAGE];
    if let Err(error) = pager_supply(objects.page, offset, &buffer) {
        reply.status = i32::from(error.0);
    }
}

fn page_out(reply: &mut SchemePacket, objects: &Objects, stats: &mut Stats, packet: &PagerPacket) {
    if packet.object != objects.page.0 {
        reply.status = i32::from(Errno::EPROTO.0);
        return;
    }
    let offset = match usize::try_from(packet.offset) {
        Ok(offset) => offset,
        Err(_) => {
            reply.status = i32::from(Errno::EINVAL.0);
            return;
        }
    };
    let word = read_word(reply, objects.page, offset);
    if reply.status != 0 {
        return;
    }
    if stats.first_word == 0 {
        stats.first_word = word;
    }
    stats.last_word = word;
    stats.page_out = stats.page_out.saturating_add(1);
    if stats.page_out == 1 {
        println!("s914: gen1 holds");
        let _ = nanosleep(HOLD_JOINED_NS);
        stats.failed = stats.failed.saturating_add(1);
        println!("s914: gen1 failed");
        reply.status = i32::from(Errno::EIO.0);
        return;
    }
    println!("s914: gen{} holds", stats.page_out);
    let _ = nanosleep(HOLD_RETRY_NS);
    stats.succeeded = stats.succeeded.saturating_add(1);
    println!("s914: gen{} done", stats.page_out);
}

/// Read the word the client stored first in the page being written back.
fn read_word(reply: &mut SchemePacket, object: Handle, offset: usize) -> u64 {
    let address = match map_object(object, offset, PAGE, prot::READ, true) {
        Ok(address) => address,
        Err(error) => {
            reply.status = i32::from(error.0);
            return 0;
        }
    };
    // SAFETY: the mapping is one readable object page at `address`.
    let word = unsafe { (address as *const u64).read_unaligned() };
    if unmap(address, PAGE).is_err() {
        reply.status = i32::from(Errno::EIO.0);
    }
    word
}

fn write_stats(reply: &mut SchemePacket, stats: &Stats) {
    if reply.response_len < STATS_LEN as u64 || reply.response_addr == 0 {
        reply.status = i32::from(Errno::EINVAL.0);
        return;
    }
    let words = [
        stats.page_out,
        stats.failed,
        stats.succeeded,
        stats.first_word,
        stats.last_word,
    ];
    let destination = reply.response_addr as *mut u8;
    let mut index = 0usize;
    for word in words {
        let bytes = word.to_le_bytes();
        // SAFETY: the kernel captured `response_len >= STATS_LEN` writable bytes at
        // `response_addr` for the duration of this request.
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                destination.add(index.saturating_mul(8)),
                bytes.len(),
            );
        }
        index = index.saturating_add(1);
    }
    reply.buffer_len = STATS_LEN as u64;
}
