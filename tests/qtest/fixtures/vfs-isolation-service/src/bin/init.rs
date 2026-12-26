// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VF08 isolation controller.
//!
//! Boots `initfsd`, `ramfsd`, the controlled `slow:` provider and `vfsd`, then
//! holds one `slow:` page read while unrelated initfs/ramfs traffic and a
//! second `slow:` namespace request run on their own lanes.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, prot};
use raven_initfs::Initfs;
use raven_proto_fs::{
    FILE_MAP_LEN, FileMapRequest, O_CREAT, O_TRUNC, O_WRONLY, OpenFlags, PROT_READ,
};
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::thread;
use raven_scheme::Client;
use raven_vfs_isolation_service::{
    PAGE, call, map_initfs_image, map_object, spawn_child, unmap, wait_scheme,
};

entry!(main);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    raven_rt::exit(2)
}

const RETRIES: usize = 3000;
const THREAD_STACK: usize = 64 * 1024;
const MAX_ATTEMPTS: usize = 9;

static OBJECT: AtomicU32 = AtomicU32::new(0);
static FAULT_DONE: AtomicU32 = AtomicU32::new(0);
static FAULT_VALUE: AtomicU32 = AtomicU32::new(0);
static SLOW_ENTERED: AtomicU32 = AtomicU32::new(0);
static SLOW_DONE: AtomicU32 = AtomicU32::new(0);
static SLOW_RESULT: AtomicU32 = AtomicU32::new(0);
static SAT_ENTERED: AtomicU32 = AtomicU32::new(0);
static SAT_DONE: AtomicU32 = AtomicU32::new(0);
static SAT_EAGAIN: AtomicU32 = AtomicU32::new(0);
static SAT_OTHER: AtomicU32 = AtomicU32::new(0);
static UNRELATED_DONE: AtomicU32 = AtomicU32::new(0);
static UNRELATED_ERROR: AtomicU32 = AtomicU32::new(0);

fn main(args: raven_rt::Args) -> i32 {
    if args.get(1) == Some("victim") {
        return victim();
    }
    match run() {
        Ok(()) => 0,
        Err(message) => {
            println!("vf08-isolation: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), &'static str> {
    let image = map_initfs_image().map_err(|_| "initfs map")?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    start(&initfs, "/usr/libexec/initfsd", "initfs:")?;
    start(&initfs, "/usr/libexec/ramfsd", "ramfs:")?;
    start(&initfs, "/server", "slow:")?;
    start(&initfs, "/usr/libexec/vfsd", "file:")?;
    println!("vf08-isolation: services ready");

    write_file("file:/tmp/unrelated", b"unrelated")?;
    let handle = Client::new()
        .open_flags("file:/slow/data", OpenFlags::READ)
        .map_err(|_| "open slow data")?;
    let request = FileMapRequest::new(0, 2 * PAGE as u64, false, PROT_READ);
    let mut encoded = [0u8; FILE_MAP_LEN];
    request.encode(&mut encoded).map_err(|_| "encode mmap")?;
    let mut response = [0u8; 16];
    let written = call(handle, &encoded, &mut response).map_err(|_| "mmap call")?;
    if written != 8 {
        return Err("mmap reply without attachment");
    }
    let object = u32::from_le_bytes([response[0], response[1], response[2], response[3]]);
    OBJECT.store(object, Ordering::Release);
    let _ = Client::new().close(handle);

    let fault = thread::spawn(fault_thread, 0, THREAD_STACK).map_err(|_| "fault thread")?;
    wait_marker("ramfs:/ready").map_err(|_| "provider did not reach the barrier")?;
    println!("vf08-isolation: pagein held");

    let slow = thread::spawn(slow_thread, 0, THREAD_STACK).map_err(|_| "slow thread")?;
    wait_count(&SLOW_ENTERED, 1).map_err(|_| "slow namespace did not start")?;
    let _ = raven_rt::nanosleep(50_000_000);
    if SLOW_DONE.load(Ordering::Acquire) != 0 {
        return Err("a same-provider request completed before the barrier");
    }

    let unrelated = thread::spawn(unrelated_thread, 0, THREAD_STACK).map_err(|_| "unrelated thread")?;
    wait_count_ms(&UNRELATED_DONE, 1, 5_000).map_err(|_| "unrelated mounts blocked")?;
    unrelated.join().map_err(|_| "unrelated join")?;
    let error = UNRELATED_ERROR.load(Ordering::Acquire);
    if error != 0 {
        return Err("unrelated mounts failed");
    }
    println!("vf08-isolation: unrelated mounts ok");

    let victim = spawn_child(&initfs, "/init", &["/init", "victim"]).map_err(|_| "victim spawn")?;
    wait_marker("ramfs:/victim").map_err(|_| "victim did not queue")?;
    let _ = raven_rt::nanosleep(10_000_000);
    raven_rt::proc_terminate(victim, 9).map_err(|_| "victim terminate")?;
    println!("vf08-isolation: owner death queued");

    let mut sat = Vec::new();
    for _ in 0..MAX_ATTEMPTS {
        sat.push(thread::spawn(saturation_thread, 0, THREAD_STACK).map_err(|_| "sat thread")?);
    }
    wait_count(&SAT_ENTERED, MAX_ATTEMPTS as u32).map_err(|_| "saturation start")?;
    let _ = raven_rt::nanosleep(5_000_000);

    write_file("ramfs:/go", b"1").map_err(|_| "release barrier")?;
    fault.join().map_err(|_| "fault join")?;
    slow.join().map_err(|_| "slow join")?;
    for thread in sat {
        thread.join().map_err(|_| "sat join")?;
    }
    wait_count(&FAULT_DONE, 1).map_err(|_| "fault completion")?;
    if FAULT_VALUE.load(Ordering::Acquire) != 0xa1 {
        return Err("faulted page bytes");
    }
    if SLOW_DONE.load(Ordering::Acquire) == 0 {
        println!(
            "vf08-isolation: slow namespace request missing errno={}",
            SLOW_RESULT.load(Ordering::Acquire)
        );
        return Err("slow namespace request missing");
    }
    let eagain = SAT_EAGAIN.load(Ordering::Acquire);
    if eagain == 0 {
        return Err("saturated lane admitted an extra request");
    }
    if SAT_DONE.load(Ordering::Acquire) + SLOW_DONE.load(Ordering::Acquire) > 8 {
        return Err("more than eight waiting operations completed");
    }
    println!(
        "vf08-isolation: saturation eagain={eagain} done={} slow={} other={}",
        SAT_DONE.load(Ordering::Acquire),
        SLOW_DONE.load(Ordering::Acquire),
        SAT_OTHER.load(Ordering::Acquire)
    );

    match fs::mount("/self", "file:") {
        Err(Errno::EDEADLK) => {}
        _ => return Err("cyclic registration was not refused"),
    }
    fs::open("file:/slow/other", 0).map_err(|_| "slow provider did not drain")?;
    let _ = raven_rt::nanosleep(10_000_000);
    let _ = fs::open("file:__lanes__", 0);
    println!("vf08-isolation: ok");
    Ok(())
}

fn start(initfs: &Initfs<'_>, path: &str, scheme: &str) -> Result<Handle, &'static str> {
    let child = spawn_child(initfs, path, &[path]).map_err(|_| "service spawn")?;
    wait_scheme(scheme, RETRIES).map_err(|_| "service ready")?;
    Ok(child)
}

fn fault_thread(_: usize) {
    let object = Handle(OBJECT.load(Ordering::Acquire));
    let Ok(address) = map_object(object, 0, 2 * PAGE, prot::READ, false) else {
        return;
    };
    // SAFETY: the mapping covers two pages; page 1 is inside it and the read is volatile.
    let value = unsafe { ((address + PAGE) as *const u8).read_volatile() };
    FAULT_VALUE.store(u32::from(value), Ordering::Release);
    let _ = unmap(address, 2 * PAGE);
    FAULT_DONE.store(1, Ordering::Release);
}

fn unrelated_thread(_: usize) {
    let result = (|| -> Result<(), Errno> {
        fs::stat("file:/etc/mounts")?;
        if fs::read_to_vec("file:/tmp/unrelated")? != b"unrelated" {
            return Err(Errno::EIO);
        }
        let mounts = fs::read_to_vec("file:/etc/mounts")?;
        if !mounts
            .windows(b"/slow slow:".len())
            .any(|window| window == b"/slow slow:")
        {
            return Err(Errno::EIO);
        }
        fs::statfs("file:/tmp")?;
        Ok(())
    })();
    if let Err(error) = result {
        UNRELATED_ERROR.store(u32::from(error.0), Ordering::Release);
    }
    UNRELATED_DONE.store(1, Ordering::Release);
}

fn slow_thread(_: usize) {
    SLOW_ENTERED.store(1, Ordering::Release);
    // Opening the path classifies the request to the slow provider lane. A root-OFD
    // Lstat would hold the root lane while resolving into slow and defeat isolation.
    match fs::open("file:/slow/other", 0) {
        Ok(_) => SLOW_DONE.store(1, Ordering::Release),
        Err(error) => SLOW_RESULT.store(u32::from(error.0), Ordering::Release),
    }
}

fn saturation_thread(_: usize) {
    SAT_ENTERED.fetch_add(1, Ordering::Release);
    match fs::open("file:/slow/other", 0) {
        Ok(_) => {
            SAT_DONE.fetch_add(1, Ordering::Release);
        }
        Err(Errno::EAGAIN) => {
            SAT_EAGAIN.fetch_add(1, Ordering::Release);
        }
        Err(error) => {
            SAT_OTHER.store(u32::from(error.0), Ordering::Release);
        }
    }
}

fn victim() -> i32 {
    write_file("ramfs:/victim", b"1").unwrap_or(());
    let _ = fs::open("file:/slow/other", 0);
    0
}

fn write_file(path: &str, bytes: &[u8]) -> Result<(), &'static str> {
    let mut file = fs::open(path, O_CREAT | O_WRONLY | O_TRUNC).map_err(|_| "create")?;
    let written = file.write(bytes).map_err(|_| "write")?;
    if written != bytes.len() {
        return Err("short write");
    }
    file.close().map_err(|_| "close")
}

fn wait_marker(path: &str) -> Result<(), ()> {
    for _ in 0..RETRIES {
        if fs::stat(path).is_ok() {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(1_000_000);
    }
    Err(())
}

fn wait_count(value: &AtomicU32, target: u32) -> Result<(), ()> {
    wait_count_ms(value, target, RETRIES as u64)
}

fn wait_count_ms(value: &AtomicU32, target: u32, millis: u64) -> Result<(), ()> {
    for _ in 0..millis {
        if value.load(Ordering::Acquire) >= target {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(1_000_000);
    }
    Err(())
}
