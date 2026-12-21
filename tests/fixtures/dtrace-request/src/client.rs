// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! One independently checked mounted UFS read, released by the serial controller.

#![no_std]
#![no_main]

use core::sync::atomic::Ordering;
use raven_abi::types::Handle;
use raven_dtrace_request_fixture::map_gate;
use raven_rt::{entry, println};
use raven_scheme::Client;

entry!(main);

fn remove_mapping(address: usize) {
    // SAFETY: main mapped this retained page before spawning; all accesses are atomic.
    let gate = unsafe {
        &*(raven_dtrace_request_fixture::GATE_VA as *const [core::sync::atomic::AtomicU32; 4])
    };
    for _ in 0..10000 {
        if gate[1].load(Ordering::Acquire) == 1 {
            if raven_rt::sys::unmap(Handle::SELF_PROC, address, 4096).is_ok() {
                gate[3].store(2, Ordering::Release);
                println!("dtrace-request-client: removed held VMA");
            }
            return;
        }
        let _ = raven_rt::sys::nanosleep(1_000_000);
    }
}

fn join_fault(address: usize) {
    // SAFETY: main mapped this retained page before spawning; all barrier accesses are atomic.
    let gate = unsafe {
        &*(raven_dtrace_request_fixture::GATE_VA as *const [core::sync::atomic::AtomicU32; 4])
    };
    for _ in 0..10000 {
        if gate[1].load(Ordering::Acquire) == 1 {
            gate[3].store(3, Ordering::Release);
            // SAFETY: main retains the read-only mapping until this worker has exited.
            if unsafe { (address as *const u8).read_volatile() } == b'0' {
                gate[3].store(4, Ordering::Release);
                println!("dtrace-request-client: joined fault verified");
            }
            return;
        }
        let _ = raven_rt::sys::nanosleep(1_000_000);
    }
}

fn main(args: raven_rt::Args) -> i32 {
    let Ok(gate) = map_gate(Handle(3)) else {
        return 1;
    };
    let client = Client::new();
    let path = args.iter().nth(1).unwrap_or("file:/mnt/ten.txt");
    let mode = args.iter().nth(2).unwrap_or("");
    let Ok(file) = client.open(path, 1) else {
        return 2;
    };
    let forward = matches!(mode, "forward-owner" | "forward-join");
    if !mode.is_empty() && !forward {
        // SAFETY: TRACE_SET takes one scalar application ID, not a tracing authority.
        // Both independently staged clients deliberately use the same untrusted hint.
        unsafe { raven_rt::sys::syscall1(raven_abi::syscall::TRACE_SET, 0x1234) };
        gate[1].store(7, Ordering::Release);
    }
    if mode == "overflow" && raven_rt::thread::spawn(flood, 0, 64 * 1024).is_err() {
        return 13;
    }
    let pager = forward
        || raven_rt::map_initfs()
            .ok()
            .and_then(|image| raven_initfs::Initfs::parse(image).ok())
            .is_some_and(|image| image.get("/pager-mode").is_some());
    let length = if forward { 4 * 4096 } else { 4096 };
    let mapped = if pager {
        let request = raven_proto_fs::FileMapRequest::new(0, length as u64, false, 1);
        let mut encoded = [0; raven_proto_fs::FILE_MAP_LEN];
        if request.encode(&mut encoded).is_err() {
            return 5;
        }
        let mut response = [0; 16];
        let result = client.call(file, &encoded, &mut response);
        if result != Ok(8) {
            println!("dtrace-request-client: FAIL map grant {result:?}");
            return 6;
        }
        let object = Handle(u32::from_le_bytes(response[..4].try_into().unwrap()));
        match raven_rt::sys::map_object(object, 0, length, raven_abi::types::prot::READ, false) {
            Ok(address) => Some((object, address)),
            Err(_) => return 7,
        }
    } else {
        None
    };
    if forward {
        let Some((object, address)) = mapped else {
            return 7;
        };
        return forward_read(gate, file, object, address, length, mode == "forward-owner");
    }
    let fail_mapping = raven_rt::map_initfs()
        .ok()
        .and_then(|image| raven_initfs::Initfs::parse(image).ok())
        .is_some_and(|image| image.get("/pager-fail-mode").is_some());
    let join_mapping = raven_rt::map_initfs()
        .ok()
        .and_then(|image| raven_initfs::Initfs::parse(image).ok())
        .is_some_and(|image| image.get("/pager-join-mode").is_some());
    let helper = if fail_mapping || join_mapping {
        let Some((_, address)) = mapped else { return 9 };
        match raven_rt::thread::spawn(
            if fail_mapping {
                remove_mapping
            } else {
                join_fault
            },
            address,
            64 * 1024,
        ) {
            Ok(thread) => Some(thread),
            Err(_) => return 10,
        }
    } else {
        None
    };
    println!("dtrace-request-client: ready");
    for _ in 0..10000 {
        if gate[2].load(Ordering::Acquire) != 0 {
            break;
        }
        let _ = raven_rt::sys::nanosleep(1_000_000);
    }
    if gate[2].load(Ordering::Acquire) == 0 {
        return 3;
    }
    let mut bytes = [0; 10];
    if let Some((object, address)) = mapped {
        for (index, byte) in bytes.iter_mut().enumerate() {
            // SAFETY: this live read-only file mapping spans one page; volatile loads
            // force the real native managed page fault after the capture release.
            *byte = unsafe { ((address + index) as *const u8).read_volatile() };
        }
        if bytes != *b"0123456789" {
            return 8;
        }
        if let Some(helper) = helper {
            if helper.join().is_err() {
                return 11;
            }
            if join_mapping && gate[3].load(Ordering::Acquire) != 4 {
                return 12;
            }
        }
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, address, 4096);
        let _ = raven_rt::sys::handle_close(object);
        println!("dtrace-request-client: mapped bytes verified");
    } else if client.pread(file, 0, &mut bytes) != Ok(10) || bytes != *b"0123456789" {
        return 4;
    }
    let _ = client.close(file);
    gate[3].store(1, Ordering::Release);
    println!("dtrace-request-client: verified");
    0
}

fn forward_read(
    gate: &[core::sync::atomic::AtomicU32; 4],
    file: Handle,
    object: Handle,
    address: usize,
    length: usize,
    owner: bool,
) -> i32 {
    use raven_rt::sys;

    let byte = |page: usize| {
        // SAFETY: the retained file mapping is readable at each page's first byte.
        unsafe { ((address + page * 4096) as *const u8).read_volatile() }
    };
    if owner && byte(0) != b'A' {
        return 14;
    }
    gate[1].store(7, Ordering::Release);
    for _ in 0..10000 {
        if gate[2].load(Ordering::Acquire) != 0 {
            break;
        }
        let _ = sys::nanosleep(1_000_000);
    }
    if gate[2].load(Ordering::Acquire) == 0 {
        return 3;
    }
    let read = if owner {
        byte(1) == b'B' && byte(2) == b'C'
    } else {
        let Ok(pid) = raven_rt::spawn::pid_for_handle(Handle::SELF_PROC.0) else {
            return 15;
        };
        let Ok(before) = raven_rt::observe::process(pid as u32) else {
            return 15;
        };
        byte(2) == b'C'
            && raven_rt::observe::process(pid as u32)
                .is_ok_and(|after| after.major_faults == before.major_faults + 2)
    };
    if !read || byte(3) != b'D' {
        return 15;
    }
    let _ = sys::unmap(Handle::SELF_PROC, address, length);
    let _ = sys::handle_close(object);
    let _ = Client::new().close(file);
    gate[3].store(1, Ordering::Release);
    0
}

fn flood(_: usize) {
    // SAFETY: the process retains this shared barrier until all its threads exit.
    let gate = unsafe {
        &*(raven_dtrace_request_fixture::GATE_VA as *const [core::sync::atomic::AtomicU32; 4])
    };
    for _ in 0..10000 {
        if gate[0].load(Ordering::Acquire) == 3 {
            for _ in 0..7000 {
                // SAFETY: THREAD_SELF has no pointer arguments.
                unsafe { raven_rt::sys::syscall0(raven_abi::syscall::THREAD_SELF) };
            }
            gate[3].store(5, Ordering::Release);
            return;
        }
        let _ = raven_rt::sys::nanosleep(1_000_000);
    }
}
