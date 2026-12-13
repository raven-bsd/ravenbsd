// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S891 pager server: serves `PageIn`/`PageOut` for the aarch64 contract scenarios. `normal`
//! records the last word written back, `fail` fails the first writeback, `slow` delays the
//! writeback so a concurrent store and sync can be observed, `dieout` exits during PageOut
//! (transport error) and `fault` always fails PageIn.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights, memobj, prot};
use raven_ipc::protocol::{self, Attachment, Opcode, PACKET_SIZE, REPLY_HANDLE, SchemePacket};
use raven_pager::{PAGE_IN, PAGE_OUT, PagerPacket};
use raven_rt::entry;
use raven_rt::println;
use raven_s891_pager::{
    PAGE, encode_reply, exit, map_object, memobj_create, nanosleep, pager_supply, recv,
    scheme_register, send, unmap,
};

entry!(main);

const STATS_WORDS: usize = 9;
const STATS_LEN: usize = STATS_WORDS * 8;
const STATS_COOKIE: u64 = 0x5338_3931_5354_4154;
/// Delay a slow writeback so a concurrent store lands while the pager owns the page.
const SLOW_NS: u64 = 500_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Normal,
    Fail,
    Slow,
    DieOut,
    Fault,
}

struct Objects {
    normal: Handle,
    readonly: Handle,
    fail: Handle,
    slow: Handle,
    dieout: Handle,
    fault: Handle,
    mprotect: Handle,
    unmap: Handle,
    tlb: Handle,
}

#[derive(Default)]
struct Stats {
    normal_page_in: u64,
    normal_page_out: u64,
    normal_last_word: u64,
    fail_page_out: u64,
    fail_ok: u64,
    slow_page_out: u64,
    slow_last_word: u64,
    slow_first_word: u64,
    fault_page_in: u64,
}

fn main(_args: raven_rt::Args) -> i32 {
    if scheme_register("pager").is_err() {
        return 1;
    }
    let normal = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 2,
    };
    let readonly = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 3,
    };
    let fail = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 3,
    };
    let slow = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 4,
    };
    let dieout = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 5,
    };
    let fault = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 6,
    };
    let mprotect = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 10,
    };
    let unmap = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 11,
    };
    let tlb = match memobj_create(PAGE, memobj::PAGER) {
        Ok(object) => object,
        Err(_) => return 12,
    };
    let objects = Objects {
        normal,
        readonly,
        fail,
        slow,
        dieout,
        fault,
        mprotect,
        unmap,
        tlb,
    };
    let mut stats = Stats::default();
    println!("s891: server ready");

    let mut bytes = [0u8; PACKET_SIZE];
    loop {
        let request = match recv(&mut bytes) {
            Ok(request) => request,
            Err(_) => continue,
        };
        let mut reply = match protocol::decode(&bytes) {
            Ok(packet) => packet,
            Err(_) => return 7,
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
            Err(_) => return 8,
        };
        if send(request, &response).is_err() {
            // A VF-13 child dies at the held completion while its PageIn reply is in flight;
            // the dead client must not take the pager server down with it.
            continue;
        }
    }
}

fn handle_open(reply: &mut SchemePacket, objects: &Objects) {
    match reply.path_bytes() {
        b"object" => attach(reply, objects.normal),
        b"readonly" => attach(reply, objects.readonly),
        b"failing" => attach(reply, objects.fail),
        b"slow" => attach(reply, objects.slow),
        b"dieout" => attach(reply, objects.dieout),
        b"fault" => attach(reply, objects.fault),
        b"mprotect" => attach(reply, objects.mprotect),
        b"unmap" => attach(reply, objects.unmap),
        b"tlb" => attach(reply, objects.tlb),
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

fn kind_of(objects: &Objects, key: u32) -> Option<Kind> {
    if key == objects.normal.0
        || key == objects.readonly.0
        || key == objects.mprotect.0
        || key == objects.unmap.0
        || key == objects.tlb.0
    {
        Some(Kind::Normal)
    } else if key == objects.fail.0 {
        Some(Kind::Fail)
    } else if key == objects.slow.0 {
        Some(Kind::Slow)
    } else if key == objects.dieout.0 {
        Some(Kind::DieOut)
    } else if key == objects.fault.0 {
        Some(Kind::Fault)
    } else {
        None
    }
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
    const STATS_COMMAND: &[u8] = b"stats";
    if reply.buffer_len == STATS_COMMAND.len() as u64 && reply.buffer_addr != 0 {
        // SAFETY: the kernel captured `buffer_len` readable bytes at `buffer_addr` in this
        // address space for the duration of the request.
        let command = unsafe {
            core::slice::from_raw_parts(reply.buffer_addr as *const u8, STATS_COMMAND.len())
        };
        if command == STATS_COMMAND {
            write_stats(reply, stats);
            return;
        }
    }
    reply.status = i32::from(Errno::EPROTO.0);
}

fn page_in(reply: &mut SchemePacket, objects: &Objects, stats: &mut Stats, packet: &PagerPacket) {
    let Some(object) = object_for(reply, objects, packet) else {
        return;
    };
    let kind = kind_of(objects, packet.object);
    if kind == Some(Kind::Fault) {
        stats.fault_page_in = stats.fault_page_in.saturating_add(1);
        reply.status = i32::from(Errno::EIO.0);
        return;
    }
    if kind == Some(Kind::Normal) {
        stats.normal_page_in = stats.normal_page_in.saturating_add(1);
        // VF-13: hold the normal PageIn briefly so the joined read and writer fault while the
        // page is in flight. This is the fixture's deterministic join window.
        let _ = nanosleep(100_000_000);
    } else if kind == Some(Kind::Slow) {
        // VF-13: the mapping-replacement row uses the untouched slow page; hold the same window.
        let _ = nanosleep(100_000_000);
    }
    let offset = match usize::try_from(packet.offset) {
        Ok(offset) => offset,
        Err(_) => {
            reply.status = i32::from(Errno::EINVAL.0);
            return;
        }
    };
    let buffer = [0u8; PAGE];
    if let Err(error) = pager_supply(object, offset, &buffer) {
        reply.status = i32::from(error.0);
    }
}

fn page_out(reply: &mut SchemePacket, objects: &Objects, stats: &mut Stats, packet: &PagerPacket) {
    let Some(object) = object_for(reply, objects, packet) else {
        return;
    };
    let offset = match usize::try_from(packet.offset) {
        Ok(offset) => offset,
        Err(_) => {
            reply.status = i32::from(Errno::EINVAL.0);
            return;
        }
    };
    match kind_of(objects, packet.object) {
        Some(Kind::Normal) => {
            stats.normal_page_out = stats.normal_page_out.saturating_add(1);
            stats.normal_last_word = read_word(reply, object, offset);
        }
        Some(Kind::Fail) => {
            stats.fail_page_out = stats.fail_page_out.saturating_add(1);
            if stats.fail_page_out == 1 {
                reply.status = i32::from(Errno::EIO.0);
                return;
            }
            stats.fail_ok = stats.fail_ok.saturating_add(1);
        }
        Some(Kind::Slow) => {
            stats.slow_page_out = stats.slow_page_out.saturating_add(1);
            let word = read_word(reply, object, offset);
            if stats.slow_page_out == 1 {
                stats.slow_first_word = word;
            }
            stats.slow_last_word = word;
            let _ = nanosleep(SLOW_NS);
        }
        Some(Kind::DieOut) => {
            println!("s891: server pageout death");
            exit(0);
        }
        Some(Kind::Fault) | None => reply.status = i32::from(Errno::EPROTO.0),
    }
}

/// Resolve the object handle a pager request names, or fail the reply.
fn object_for(reply: &mut SchemePacket, objects: &Objects, packet: &PagerPacket) -> Option<Handle> {
    let object = if packet.object == objects.normal.0 {
        objects.normal
    } else if packet.object == objects.readonly.0 {
        objects.readonly
    } else if packet.object == objects.fail.0 {
        objects.fail
    } else if packet.object == objects.slow.0 {
        objects.slow
    } else if packet.object == objects.dieout.0 {
        objects.dieout
    } else if packet.object == objects.fault.0 {
        objects.fault
    } else if packet.object == objects.mprotect.0 {
        objects.mprotect
    } else if packet.object == objects.unmap.0 {
        objects.unmap
    } else if packet.object == objects.tlb.0 {
        objects.tlb
    } else {
        reply.status = i32::from(Errno::EPROTO.0);
        return None;
    };
    Some(object)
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
        stats.normal_page_in,
        stats.normal_page_out,
        stats.normal_last_word,
        stats.fail_page_out,
        stats.fail_ok,
        stats.slow_page_out,
        stats.slow_last_word,
        stats.slow_first_word,
        stats.fault_page_in,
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
