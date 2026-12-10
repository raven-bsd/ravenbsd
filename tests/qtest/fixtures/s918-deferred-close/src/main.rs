// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S918 per-server deferred-close fixture.
//!
//! The controller spawns a churn target (`s918a`), one close-churn client, an unrelated
//! server (`s918b`) and an exiting server (`s918d`). The target stops receiving once it
//! has served the churn opens and duplicates, so the client's exit leaves one deferred last-close
//! notice per open file queued. The unrelated server then receives while that backlog exists: the
//! kernel trace shows whether it serviced another server's backlog. The target later resumes and
//! must deliver every final close exactly once and in order. The exiting server checks that
//! notices for a dead server are dropped with the server, not retained.
//!
//! Roles are selected by `argv[1]`; the parent spawns every role and waits for it.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls and the mapped initfs image; every block documents its contract.

use core::arch::asm;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, Rights, Timespec, clock};
use raven_initfs::Initfs;
use raven_ipc::protocol::{self, Opcode, PACKET_SIZE, SchemePacket};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};

entry!(main);

/// Churn files opened by the churn client.
const FILES: usize = 4;
/// Duplicates per churn file.
const DUP: usize = 32;
/// Final CLOSE requests the churn files owe: one per server reference.
const CHURN_CLOSES: usize = FILES * (DUP + 1);
/// Server-file cookie base for churn files.
const COOKIE_BASE: u64 = 0x9180_0000;
/// Server-file cookie for a non-churn (probe) open.
const COOKIE_PROBE: u64 = 0x9180_ffff;
/// How long the target stops receiving while the notices accumulate.
const TARGET_PAUSE_NS: u64 = 10_000_000_000;
/// How long the churn client holds its handles before exiting.
const CHURN_HOLD_NS: u64 = 1_000_000_000;
/// How long the exiting server stays alive after serving its one open.
const EXIT_SERVER_PAUSE_NS: u64 = 3_000_000_000;
/// How long the exiting server's client holds its handle before exiting.
const EXIT_CLIENT_HOLD_NS: u64 = 1_000_000_000;
/// Sleep between target polls.
const POLL_NS: u64 = 20_000_000;
/// Poll attempts before the target drain is declared stalled.
const POLL_LIMIT: usize = 400;
/// Open retries while a role registers.
const RETRIES: usize = 2000;
/// Sleep between a failed open and its retry.
const RETRY_NS: u64 = 1_000_000;
/// Open flag: read and write.
const O_RDWR: u32 = 3;

/// Raw `syscall` instruction.
#[inline(always)]
fn syscall6(
    number: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let result: isize;
    // SAFETY: the caller passes valid registers for the S11 ABI; the kernel validates every
    // pointer and handle.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => result,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            in("r8") a4,
            in("r9") a5,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    result
}

fn syscall1(number: usize, a0: usize) -> isize {
    syscall6(number, a0, 0, 0, 0, 0, 0)
}

fn syscall2(number: usize, a0: usize, a1: usize) -> isize {
    syscall6(number, a0, a1, 0, 0, 0, 0)
}

fn syscall3(number: usize, a0: usize, a1: usize, a2: usize) -> isize {
    syscall6(number, a0, a1, a2, 0, 0, 0)
}

fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

fn exit(code: i32) -> ! {
    let _ = syscall1(Syscall::EXIT as usize, code as usize);
    loop {
        core::hint::spin_loop();
    }
}

fn nanosleep(ns: u64) {
    let _ = syscall1(Syscall::NANOSLEEP as usize, ns as usize);
}

/// Monotonic nanoseconds for the unrelated-server receive measurement.
fn now_ns() -> u64 {
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let result = syscall3(
        Syscall::CLOCK_GET as usize,
        clock::MONOTONIC as usize,
        &mut ts as *mut Timespec as usize,
        0,
    );
    if result != 0 {
        return 0;
    }
    let seconds = if ts.tv_sec < 0 { 0 } else { ts.tv_sec as u64 };
    let nanos = if ts.tv_nsec < 0 { 0 } else { ts.tv_nsec as u64 };
    seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos)
}

fn scheme_register(name: &str) -> Result<(), Errno> {
    checked(syscall3(
        Syscall::SCHEME_REGISTER as usize,
        name.as_ptr() as usize,
        name.len(),
        Handle::SELF_PROC.0 as usize,
    ))
    .map(|_| ())
}

fn open(path: &str, flags: u32) -> Result<Handle, Errno> {
    let handle = checked(syscall6(
        Syscall::OPEN as usize,
        path.as_ptr() as usize,
        path.len(),
        flags as usize,
        0,
        0,
        0,
    ))?;
    u32::try_from(handle).map(Handle).map_err(|_| Errno::EINVAL)
}

fn open_retry(path: &str, flags: u32) -> Result<Handle, Errno> {
    let mut attempt = 0usize;
    while attempt < RETRIES {
        match open(path, flags) {
            Ok(handle) => return Ok(handle),
            Err(Errno::ENOENT) => {
                nanosleep(RETRY_NS);
                attempt = attempt.saturating_add(1);
            }
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

fn close(handle: Handle) -> Result<(), Errno> {
    checked(syscall1(Syscall::CLOSE as usize, handle.0 as usize)).map(|_| ())
}

fn dup(handle: Handle, mask: u32) -> Result<Handle, Errno> {
    let duplicate = checked(syscall2(
        Syscall::DUP as usize,
        handle.0 as usize,
        mask as usize,
    ))?;
    u32::try_from(duplicate)
        .map(Handle)
        .map_err(|_| Errno::EINVAL)
}

fn recv(packet: &mut [u8]) -> Result<Handle, Errno> {
    let handle = checked(syscall2(
        Syscall::RECV as usize,
        packet.as_mut_ptr() as usize,
        packet.len(),
    ))?;
    u32::try_from(handle).map(Handle).map_err(|_| Errno::EINVAL)
}

fn send(request: Handle, packet: &[u8]) -> Result<(), Errno> {
    checked(syscall3(
        Syscall::SEND as usize,
        request.0 as usize,
        packet.as_ptr() as usize,
        packet.len(),
    ))
    .map(|_| ())
}

fn call(handle: Handle, request: &[u8], response: Option<&mut [u8]>) -> Result<usize, Errno> {
    let (pointer, length) = match response {
        Some(buffer) => (buffer.as_mut_ptr() as usize, buffer.len()),
        None => (0, 0),
    };
    checked(syscall6(
        Syscall::CALL as usize,
        handle.0 as usize,
        request.as_ptr() as usize,
        request.len(),
        pointer,
        length,
        0,
    ))
}

fn proc_wait(process: Handle) -> Result<i32, Errno> {
    let mut code = -1i32;
    checked(syscall2(
        Syscall::PROC_WAIT as usize,
        process.0 as usize,
        &mut code as *mut i32 as usize,
    ))?;
    Ok(code)
}

fn encode(packet: &SchemePacket) -> Option<[u8; PACKET_SIZE]> {
    let mut bytes = [0u8; PACKET_SIZE];
    protocol::encode(packet, &mut bytes).ok()?;
    Some(bytes)
}

/// Request bytes captured from the caller into this address space.
fn captured_request(packet: &SchemePacket) -> &[u8] {
    let length = usize::try_from(packet.buffer_len)
        .unwrap_or(0)
        .min(protocol::MAX_DATA);
    if length == 0 || packet.buffer_addr == 0 {
        return &[];
    }
    // SAFETY: the kernel captured `buffer_len` readable bytes at `buffer_addr` in this address
    // space for the whole request; `length` is bounded by `MAX_DATA`.
    unsafe { core::slice::from_raw_parts(packet.buffer_addr as *const u8, length) }
}

/// Write the churn counters into a CALL response buffer owned by the caller.
fn write_counters(packet: &SchemePacket, count: usize, order_bad: bool, account_bad: bool) {
    if packet.response_len < 24 || packet.response_addr == 0 {
        return;
    }
    let mut bytes = [0u8; 24];
    let values = [
        u64::try_from(count).unwrap_or(u64::MAX),
        u64::from(order_bad),
        u64::from(account_bad),
    ];
    let mut index = 0usize;
    while index < values.len() {
        bytes[index * 8..index * 8 + 8].copy_from_slice(&values[index].to_le_bytes());
        index += 1;
    }
    // SAFETY: the kernel captured 24 writable bytes at `response_addr` for this CALL.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), packet.response_addr as *mut u8, 24);
    }
}

fn word(bytes: &[u8], index: usize) -> u64 {
    let mut value = [0u8; 8];
    value.copy_from_slice(&bytes[index * 8..index * 8 + 8]);
    u64::from_le_bytes(value)
}

/// Churn target: serves opens and duplicates, then stops receiving while the client exits.
fn server_churn() -> i32 {
    if scheme_register("s918a").is_err() {
        println!("s918: failed a register");
        return 1;
    }
    println!("s918: a ready");
    let mut churn_closes = 0usize;
    let mut seen = [0u32; FILES];
    let mut last: Option<usize> = None;
    let mut order_bad = false;
    let mut account_bad = false;
    let mut pause_pending = false;
    let mut paused = false;
    let mut stop = false;
    let mut bytes = [0u8; PACKET_SIZE];
    while !stop {
        let request = match recv(&mut bytes) {
            Ok(handle) => handle,
            Err(_) => continue,
        };
        let mut reply = match protocol::decode(&bytes) {
            Ok(packet) => packet,
            Err(_) => continue,
        };
        reply.status = 0;
        let opcode = reply.opcode;
        if opcode == Opcode::Open.as_u16() {
            let path = reply.path_bytes();
            reply.server_cookie = if path.len() == 2
                && path[0] == b'f'
                && path[1].is_ascii_digit()
            {
                let index = usize::from(path[1] - b'0');
                COOKIE_BASE.saturating_add(u64::try_from(index).unwrap_or(0))
            } else {
                COOKIE_PROBE
            };
        } else if opcode == Opcode::Close.as_u16() {
            let cookie = reply.server_cookie;
            if cookie >= COOKIE_BASE && cookie < COOKIE_BASE.saturating_add(FILES as u64) {
                let index = usize::try_from(cookie - COOKIE_BASE).unwrap_or(0);
                if last != Some(index) && seen.get(index).copied().unwrap_or(0) > 0 {
                    order_bad = true;
                }
                last = Some(index);
                let entry = &mut seen[index];
                if *entry as usize >= DUP + 1 {
                    account_bad = true;
                }
                *entry = entry.saturating_add(1);
                churn_closes = churn_closes.saturating_add(1);
            }
        } else if opcode == Opcode::Call.as_u16() {
            let request_bytes = captured_request(&reply);
            if request_bytes == b"count" {
                write_counters(&reply, churn_closes, order_bad, account_bad);
                reply.buffer_len = 24;
            } else if request_bytes == b"sync" {
                // Served after every earlier DUP in the FIFO queue: the client may now exit.
                reply.buffer_len = 0;
                pause_pending = true;
            } else if request_bytes == b"stop" {
                reply.buffer_len = 0;
                stop = true;
            } else {
                reply.buffer_len = 0;
            }
        } else {
            reply.buffer_len = 0;
        }
        if let Some(encoded) = encode(&reply) {
            let _ = send(request, &encoded);
        }
        if pause_pending && !paused {
            paused = true;
            println!("s918: a paused");
            nanosleep(TARGET_PAUSE_NS);
            println!("s918: a resume");
        }
    }
    0
}

/// Unrelated server: must serve only its own queue and never the churn target's backlog.
fn server_other() -> i32 {
    if scheme_register("s918b").is_err() {
        println!("s918: failed b register");
        return 1;
    }
    println!("s918: b ready");
    let mut bytes = [0u8; PACKET_SIZE];
    loop {
        let request = match recv(&mut bytes) {
            Ok(handle) => handle,
            Err(_) => continue,
        };
        let mut reply = match protocol::decode(&bytes) {
            Ok(packet) => packet,
            Err(_) => continue,
        };
        reply.status = 0;
        let mut stop = false;
        if reply.opcode == Opcode::Call.as_u16() {
            stop = captured_request(&reply) == b"stop";
            reply.buffer_len = 0;
        } else if reply.opcode == Opcode::Open.as_u16() {
            reply.server_cookie = 1;
        }
        if let Some(encoded) = encode(&reply) {
            let _ = send(request, &encoded);
        }
        if stop {
            return 0;
        }
    }
}

/// Close-churn client: opens `FILES` descriptions, duplicates each `DUP` times and exits without
/// closing them, so teardown defers one last-close notice per description.
fn churn_client() -> i32 {
    let prefix = b"s918a:f";
    let mut first: Option<Handle> = None;
    let mut index = 0usize;
    while index < FILES {
        let mut path = [0u8; 8];
        path[..prefix.len()].copy_from_slice(prefix);
        path[prefix.len()] = b'0' + u8::try_from(index).unwrap_or(0);
        let Ok(text) = core::str::from_utf8(&path) else {
            println!("s918: failed churn path");
            return 1;
        };
        let handle = match open(text, O_RDWR) {
            Ok(handle) => handle,
            Err(_) => {
                println!("s918: failed churn open");
                return 1;
            }
        };
        if first.is_none() {
            first = Some(handle);
        }
        let mut duplicate = 0usize;
        while duplicate < DUP {
            if dup(handle, Rights::ALL.bits()).is_err() {
                println!("s918: failed churn dup");
                return 1;
            }
            duplicate = duplicate.saturating_add(1);
        }
        index = index.saturating_add(1);
    }
    if let Some(handle) = first {
        // The target replies only after every earlier DUP is served, then stops receiving.
        let _ = call(handle, b"sync", None);
    }
    println!("s918: c churn ready");
    nanosleep(CHURN_HOLD_NS);
    println!("s918: c exits");
    0
}

/// Exiting server: serves one open and exits while the client's last-close notice is queued.
fn server_exit() -> i32 {
    if scheme_register("s918d").is_err() {
        println!("s918: failed d register");
        return 1;
    }
    println!("s918: d ready");
    let mut bytes = [0u8; PACKET_SIZE];
    let request = match recv(&mut bytes) {
        Ok(handle) => handle,
        Err(_) => return 1,
    };
    let mut reply = match protocol::decode(&bytes) {
        Ok(packet) => packet,
        Err(_) => return 1,
    };
    reply.status = 0;
    if reply.opcode == Opcode::Open.as_u16() {
        reply.server_cookie = 1;
    }
    if let Some(encoded) = encode(&reply) {
        let _ = send(request, &encoded);
    }
    println!("s918: d serve");
    nanosleep(EXIT_SERVER_PAUSE_NS);
    0
}

/// Exiting server client: holds its description until the server has stopped receiving.
fn exit_client() -> i32 {
    match open_retry("s918d:x", O_RDWR) {
        Ok(handle) => {
            let _ = handle;
        }
        Err(_) => {
            println!("s918: failed f open");
            return 1;
        }
    }
    println!("s918: f open");
    nanosleep(EXIT_CLIENT_HOLD_NS);
    0
}

fn spawn_role(initfs: &Initfs<'_>, role: &str) -> Result<Handle, SpawnError> {
    let args = ["/init", role];
    spawn(
        initfs,
        "/init",
        &SpawnOptions {
            args: &args,
            env: &[],
        },
    )
}

fn wait_ok(process: Handle) -> bool {
    matches!(proc_wait(process), Ok(0))
}

fn fail(message: &str) -> ! {
    println!("s918: failed {message}");
    exit(1)
}

fn controller(initfs: &Initfs<'_>) -> Result<(), &'static str> {
    let target = spawn_role(initfs, "a").map_err(|_| "a spawn")?;
    let probe = open_retry("s918a:count", O_RDWR).map_err(|_| "a probe")?;
    let _ = close(probe);

    let churn = spawn_role(initfs, "churn").map_err(|_| "churn spawn")?;
    if !wait_ok(churn) {
        return Err("churn exit");
    }

    let other = spawn_role(initfs, "b").map_err(|_| "b spawn")?;
    let start = now_ns();
    let other_file = open_retry("s918b:x", O_RDWR).map_err(|_| "b open")?;
    let elapsed = now_ns().saturating_sub(start);
    let mut sink = [0u8; 1];
    let _ = call(other_file, b"ping", Some(&mut sink));
    let _ = close(other_file);
    let other_stop = open_retry("s918b:stop", O_RDWR).map_err(|_| "b stop open")?;
    let _ = call(other_stop, b"stop", None);
    let _ = close(other_stop);
    if !wait_ok(other) {
        return Err("b exit");
    }
    println!("s918: b open_ns={elapsed}");

    let mut closes = 0usize;
    let mut order_ok = false;
    let mut account_ok = false;
    let mut attempt = 0usize;
    while attempt < POLL_LIMIT {
        let handle = open_retry("s918a:count", O_RDWR).map_err(|_| "count open")?;
        let mut counters = [0u8; 24];
        let result = call(handle, b"count", Some(&mut counters));
        let _ = close(handle);
        if let Ok(24) = result {
            closes = usize::try_from(word(&counters, 0)).unwrap_or(usize::MAX);
            order_ok = word(&counters, 1) == 0;
            account_ok = word(&counters, 2) == 0;
            if closes == CHURN_CLOSES {
                break;
            }
        }
        nanosleep(POLL_NS);
        attempt = attempt.saturating_add(1);
    }
    if closes != CHURN_CLOSES {
        println!("s918: failed churn closes={closes} expected={CHURN_CLOSES}");
        return Err("churn close count");
    }
    if !order_ok {
        return Err("churn close order");
    }
    if !account_ok {
        return Err("churn close account");
    }
    let target_stop = open_retry("s918a:stop", O_RDWR).map_err(|_| "a stop open")?;
    let _ = call(target_stop, b"stop", None);
    let _ = close(target_stop);
    if !wait_ok(target) {
        return Err("a exit");
    }
    println!("s918: churn closes={closes} order=ok account=ok");

    let exiting = spawn_role(initfs, "d").map_err(|_| "d spawn")?;
    let client = spawn_role(initfs, "f").map_err(|_| "f spawn")?;
    if !wait_ok(client) {
        return Err("f exit");
    }
    if !wait_ok(exiting) {
        return Err("d exit");
    }
    Ok(())
}

fn main(args: raven_rt::Args) -> i32 {
    if let Some(role) = args.get(1) {
        return match role {
            "a" => server_churn(),
            "b" => server_other(),
            "churn" => churn_client(),
            "d" => server_exit(),
            "f" => exit_client(),
            _ => 2,
        };
    }
    let image = match raven_rt::sys::map_initfs() {
        Ok(image) => image,
        Err(_) => fail("initfs map"),
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => fail("initfs parse"),
    };
    match controller(&initfs) {
        Ok(()) => {
            println!("s918: ok");
            0
        }
        Err(message) => fail(message),
    }
}
