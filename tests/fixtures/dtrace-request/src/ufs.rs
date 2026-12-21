// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Real UFS provider with a bounded fixture-only hold before one READ dispatch.

#![no_std]
#![no_main]

extern crate alloc;
use alloc::boxed::Box;
use core::sync::atomic::Ordering;
use raven_abi::types::Handle;
use raven_dtrace_request_fixture::{forward_mode, map_gate};
use raven_pager::managed::{FILE_PAGE_IN_RUN, ManagedPacket};
use raven_rt::{entry, println};
use raven_scheme::Server;

entry!(main);

fn dispatch_worker<F: FnOnce() + Send>(work: F) -> Result<(), raven_abi::errno::Errno> {
    fn run<F: FnOnce() + Send>(argument: usize) {
        // SAFETY: dispatch_worker transfers this one Box to the new thread and waits for
        // kernel-confirmed thread exit before any borrowed captures can go out of scope.
        let work = unsafe { Box::from_raw(argument as *mut F) };
        work();
    }
    let argument = Box::into_raw(Box::new(work));
    let thread = match raven_rt::thread::spawn(run::<F>, argument as usize, 128 * 1024) {
        Ok(thread) => thread,
        Err(error) => {
            // SAFETY: no worker started, so ownership remains here.
            drop(unsafe { Box::from_raw(argument) });
            return Err(error);
        }
    };
    while !thread.is_finished() {
        let _ = raven_rt::sys::nanosleep(1_000_000);
    }
    thread.join()
}

fn main(_: raven_rt::Args) -> i32 {
    let Ok(gate) = map_gate(Handle(3)) else {
        return 1;
    };
    let Ok(disk) = fsd_ufs::block::open_partition("block:0", 1) else {
        return 2;
    };
    let Ok(view) = fsd_ufs::UfsView::mount(disk, true) else {
        return 3;
    };
    let mut handler = fsd_ufs::FsHandler::new(view);
    let Ok(mut server) = Server::register("ufs") else {
        return 4;
    };
    let forward = forward_mode();
    let register = if forward {
        raven_scheme::provider::register_forward_fill
    } else {
        raven_scheme::provider::register
    };
    let Ok(ctl) = register(server.provider_handle(), true) else {
        return 7;
    };
    handler.set_provider_ctl(ctl);
    println!("dtrace-request-ufs: ready");
    loop {
        let Some(packet) = server.poll(None) else {
            continue;
        };
        if packet.packet.opcode == 1 {
            handler.expect_open(packet.packet.file_id, packet.packet.path_bytes());
        }
        let run = if forward && packet.packet.opcode == 7 && packet.packet.file_id == 0 {
            let len = packet.packet.data_len as usize;
            packet.packet.data.get(..len).and_then(|bytes| {
                ManagedPacket::decode(bytes)
                    .ok()
                    .filter(|packet| packet.op == FILE_PAGE_IN_RUN)
            })
        } else {
            None
        };
        let hold = gate[0].load(Ordering::Acquire);
        let legacy = hold == 1
            && (packet.packet.opcode == 2
                || (packet.packet.opcode == 7 && packet.packet.file_id == 0));
        let forward_run = run.filter(|_| hold == 3);
        if legacy || forward_run.is_some() {
            if let Some(run) = forward_run {
                println!(
                    "dtrace-request-ufs: held forward page={} count={}",
                    run.page, run.run_pages
                );
                gate[1].store(u32::from(run.run_pages), Ordering::Release);
            } else {
                gate[1].store(1, Ordering::Release);
                println!("dtrace-request-ufs: held");
            }
            let mut released = false;
            for _ in 0..10000 {
                if gate[0].load(Ordering::Acquire) != hold {
                    released = true;
                    break;
                }
                let _ = raven_rt::sys::nanosleep(1_000_000);
            }
            if !released {
                println!("dtrace-request-ufs: FAIL hold timeout");
                return 5;
            }
        }
        if legacy {
            if dispatch_worker(|| {
                let _ = server.dispatch(packet, &mut handler);
            })
            .is_err()
            {
                println!("dtrace-request-ufs: FAIL worker");
                return 6;
            }
        } else {
            let _ = server.dispatch(packet, &mut handler);
        }
    }
}
