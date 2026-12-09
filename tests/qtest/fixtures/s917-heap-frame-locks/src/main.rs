// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S917 heap/frame-lock fixture.
//!
//! The controller spawns a scheme server and drives page-sized and 128-page reads through the
//! capture window. Each read allocates kernel-owned frames and releases them when the request is
//! retired, so the kernel's `s917: release` counters show whether the release is one lock per
//! frame or one lock per bounded batch. The controller also performs an unaligned read (capture
//! offset one byte) and repeated 128-page reads for frame pressure. Kernel heap growth runs from
//! the `s917-heapcheck` boot probe, because a guest cannot force a kernel allocation large enough.
//!
//! Roles are selected by `argv[1]`; the controller spawns the server from its own image.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Mapped buffers and the raw scheme packet; every block documents its contract.

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_ipc::protocol::{self, Opcode, PACKET_SIZE};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_rt::sys::{
    exit, handle_close, map_anonymous, map_initfs, nanosleep, open, read, scheme_register, recv,
    send, unmap,
};

entry!(main);

/// Page size.
const PAGE: usize = 4096;
/// Read and write open flags.
const O_RDWR: u32 = 3;
/// Controller retries while the server registers its scheme.
const RETRIES: usize = 2000;

fn fail(message: &str) -> ! {
    println!("s917: failed {message}");
    exit(1)
}

/// Fill a mapped buffer.
///
/// # Safety
///
/// `address..address + len` must be a writable mapping of this process.
unsafe fn fill(address: usize, len: usize, value: u8) {
    // SAFETY: the caller guarantees a writable mapping of `len` bytes.
    unsafe {
        core::ptr::write_bytes(address as *mut u8, value, len);
    }
}

/// True when every byte in the range equals `value`.
///
/// # Safety
///
/// `address..address + len` must be a readable mapping of this process.
unsafe fn all_equal(address: usize, len: usize, value: u8) -> bool {
    let mut index = 0usize;
    while index < len {
        // SAFETY: the caller guarantees a readable mapping of `len` bytes.
        if unsafe { *(address as *const u8).add(index) } != value {
            return false;
        }
        index = index.saturating_add(1);
    }
    true
}

fn open_retry(path: &str) -> Result<Handle, Errno> {
    let mut attempt = 0usize;
    while attempt < RETRIES {
        match open(path, O_RDWR) {
            Ok(handle) => return Ok(handle),
            Err(Errno::ENOENT) => {
                let _ = nanosleep(1_000_000);
                attempt = attempt.saturating_add(1);
            }
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

fn read_pages(handle: Handle, pages: usize) -> bool {
    let len = pages.saturating_mul(PAGE);
    let buffer = match map_anonymous(len) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    // SAFETY: `buffer` is a writable private mapping of `pages` pages.
    unsafe { fill(buffer, len, 0) };
    // SAFETY: `buffer` is the live private mapping.
    let slice = unsafe { core::slice::from_raw_parts_mut(buffer as *mut u8, len) };
    let ok = read(handle, slice) == Ok(len)
        // SAFETY: `buffer` is still the live private mapping.
        && unsafe { all_equal(buffer, len, 0x5a) };
    let _ = unmap(Handle::SELF_PROC, buffer, len);
    ok
}

/// A read whose buffer starts one byte into a page: the capture must honour the offset and leave
/// the bytes outside the requested window untouched.
fn unaligned_read(handle: Handle) -> bool {
    let len = PAGE - 1;
    let buffer = match map_anonymous(2 * PAGE) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    // SAFETY: `buffer` is a writable private mapping of two pages.
    unsafe { fill(buffer, 2 * PAGE, 0) };
    let start = buffer.saturating_add(1);
    // SAFETY: `start..start + len` is inside the live private mapping.
    let slice = unsafe { core::slice::from_raw_parts_mut(start as *mut u8, len) };
    let ok = read(handle, slice) == Ok(len)
        // SAFETY: the whole mapping is readable.
        && unsafe { all_equal(start, len, 0x5a) }
        // SAFETY: the byte before and the page tail outside the request stay zero.
        && unsafe { *(buffer as *const u8) == 0 }
        // SAFETY: the page tail outside the request stays zero.
        && unsafe { *(start as *const u8).add(len) == 0 };
    let _ = unmap(Handle::SELF_PROC, buffer, 2 * PAGE);
    ok
}

/// Scheme server role: answer every read by filling the kernel-mapped capture span.
fn server() -> i32 {
    if scheme_register("s917").is_err() {
        println!("s917: server register failed");
        return 1;
    }
    println!("s917: server ready");
    let mut request_bytes = [0u8; PACKET_SIZE];
    loop {
        let request = match recv(&mut request_bytes) {
            Ok(handle) => handle,
            Err(_) => continue,
        };
        let mut reply = match protocol::decode(&request_bytes) {
            Ok(packet) => packet,
            Err(_) => continue,
        };
        reply.status = 0;
        if reply.opcode == Opcode::Read.as_u16() {
            let len = usize::try_from(reply.buffer_len).unwrap_or(usize::MAX);
            // SAFETY: the kernel mapped the capture span writable for this read request.
            unsafe { fill(reply.buffer_addr as usize, len, 0x5a) };
            reply.buffer_len = len as u64;
        }
        let mut reply_bytes = [0u8; PACKET_SIZE];
        if protocol::encode(&reply, &mut reply_bytes).is_err() {
            continue;
        }
        let _ = send(request, &reply_bytes);
    }
}

fn spawn_server(initfs: &Initfs<'_>) -> Result<Handle, SpawnError> {
    let args = ["/init", "server"];
    spawn(
        initfs,
        "/init",
        &SpawnOptions {
            args: &args,
            env: &[],
        },
    )
}

fn controller() -> i32 {
    let image = match map_initfs() {
        Ok(image) => image,
        Err(_) => fail("initfs map"),
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => fail("initfs parse"),
    };
    let _server = match spawn_server(&initfs) {
        Ok(handle) => handle,
        Err(_) => fail("server spawn"),
    };
    let control = match open_retry("s917:buf") {
        Ok(handle) => handle,
        Err(_) => fail("server did not register"),
    };

    if !read_pages(control, 1) {
        fail("one-page capture");
    }
    println!("s917: capture ok");

    if !unaligned_read(control) {
        fail("unaligned capture");
    }
    println!("s917: alignment ok");

    if !read_pages(control, 128) {
        fail("128-page capture");
    }

    // Eight 128-page captures release 1,024 frames through the bounded release path.
    let mut round = 0usize;
    while round < 8 {
        if !read_pages(control, 128) {
            fail("pressure capture");
        }
        round = round.saturating_add(1);
    }
    println!("s917: pressure ok");

    let _ = handle_close(control);
    println!("s917: matrix ok");
    0
}

fn main(args: raven_rt::Args) -> i32 {
    if args.get(1) == Some("server") {
        return server();
    }
    controller()
}
