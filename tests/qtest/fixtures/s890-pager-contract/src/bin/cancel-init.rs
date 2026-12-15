// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Hold an admitted PageIn, terminate its owner, then resolve the same page for a survivor.
//! Request admission, not a sleep, orders termination after entry to the pager wait.

#![no_std]
#![no_main]

use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, Rights, memobj, prot};
use raven_initfs::Initfs;
use raven_ipc::protocol::{self, Attachment, Opcode, PACKET_SIZE, REPLY_HANDLE, SchemePacket};
use raven_pager::{PAGE_IN, PagerPacket};
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys::syscall2;
use raven_rt::{entry, println};
use raven_s890_pager::{
    PAGE, encode_reply, fail, handle_close, map_object, memobj_create, pager_supply, proc_wait,
    recv, result, scheme_register, send, unmap,
};

entry!(main);

const TERMINATED: i32 = 73;

fn main(_args: raven_rt::Args) -> i32 {
    let header = map_object(Handle::INITFS, 0, PAGE, prot::READ, false)
        .unwrap_or_else(|_| fail("cancel initfs header"));
    // SAFETY: the C7 header total_size is a u64 at byte 40 in the readable header page.
    let total = unsafe { ((header + 40) as *const u64).read_unaligned() };
    unmap(header, PAGE).unwrap_or_else(|_| fail("cancel header unmap"));
    let total = usize::try_from(total).unwrap_or_else(|_| fail("cancel initfs size"));
    if total == 0 || !total.is_multiple_of(PAGE) {
        fail("cancel initfs size");
    }
    let base = map_object(Handle::INITFS, 0, total, prot::READ, false)
        .unwrap_or_else(|_| fail("cancel initfs map"));
    // SAFETY: the entire initfs object is mapped read-only for total bytes.
    let image = unsafe { core::slice::from_raw_parts(base as *const u8, total) };
    let initfs = Initfs::parse(image).unwrap_or_else(|_| fail("cancel initfs parse"));
    scheme_register("cancel").unwrap_or_else(|_| fail("cancel register"));
    let object = memobj_create(PAGE, memobj::PAGER).unwrap_or_else(|_| fail("cancel object"));
    let victim = child(&initfs, "victim");
    let (held, _) = admitted_page_in(object);
    println!("pager-cancel: victim pagein admitted");
    // SAFETY: victim is the spawned child handle, which carries SIGNAL; code is an i32.
    result(unsafe {
        syscall2(
            Syscall::PROC_TERMINATE as usize,
            victim.0 as usize,
            TERMINATED as usize,
        )
    })
    .unwrap_or_else(|_| fail("cancel terminate"));
    if proc_wait(victim) != Ok(TERMINATED) {
        fail("cancel requested status lost");
    }
    handle_close(victim).unwrap_or_else(|_| fail("cancel victim handle"));
    handle_close(held).unwrap_or_else(|_| fail("cancel held request"));
    println!("pager-cancel: victim exit=73 ok");

    let survivor = child(&initfs, "survivor");
    println!("pager-cancel: survivor spawned");
    let (request, mut reply) = admitted_page_in(object);
    println!("pager-cancel: survivor pagein admitted");
    pager_supply(object, 0, &[0x5a; PAGE]).unwrap_or_else(|_| fail("cancel supply"));
    reply.status = 0;
    reply.data_len = 0;
    let bytes = encode_reply(&reply).unwrap_or_else(|_| fail("cancel pagein encode"));
    send(request, &bytes).unwrap_or_else(|_| fail("cancel pagein reply"));
    if proc_wait(survivor) != Ok(0) {
        fail("cancel survivor status");
    }
    handle_close(survivor).unwrap_or_else(|_| fail("cancel survivor handle"));
    handle_close(object).unwrap_or_else(|_| fail("cancel object close"));
    unmap(base, total).unwrap_or_else(|_| fail("cancel initfs unmap"));
    println!("pager-cancel: ok");
    0
}

fn child(initfs: &Initfs<'_>, mode: &str) -> Handle {
    spawn(
        initfs,
        "/client",
        &SpawnOptions {
            args: &["/client", mode],
            env: &[],
        },
    )
    .unwrap_or_else(|_| fail("cancel spawn"))
}

fn admitted_page_in(object: Handle) -> (Handle, SchemePacket) {
    let mut bytes = [0u8; PACKET_SIZE];
    loop {
        let request = recv(&mut bytes).unwrap_or_else(|_| fail("cancel receive"));
        let mut reply = protocol::decode(&bytes).unwrap_or_else(|_| fail("cancel decode"));
        if reply.opcode == Opcode::Call.as_u16() {
            let packet = PagerPacket::decode(reply.data_bytes())
                .unwrap_or_else(|_| fail("cancel pager packet"));
            if packet.kind != PAGE_IN || packet.object != object.0 || packet.offset != 0 {
                fail("cancel wrong pagein");
            }
            return (request, reply);
        }
        if reply.opcode != Opcode::Open.as_u16() || reply.path_bytes() != b"page" {
            fail("cancel unexpected operation");
        }
        reply.status = 0;
        reply.flags |= REPLY_HANDLE;
        reply.attach_count = 1;
        reply.attach[0] = Attachment {
            handle: object.0,
            rights_mask: Rights::READ.union(Rights::MAP).0,
        };
        reply.data_len = 0;
        let response = encode_reply(&reply).unwrap_or_else(|_| fail("cancel open encode"));
        send(request, &response).unwrap_or_else(|_| fail("cancel open reply"));
    }
}
