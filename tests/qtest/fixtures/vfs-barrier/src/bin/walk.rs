// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! R06 held successful walk: vfsd pins the mount lease after the final CHILD, the mount is
//! EBUSY until the open completes, remains EBUSY while its descriptor is live, and unmounts only
//! after the last close releases the broker lease.

#![no_std]
#![no_main]

extern crate alloc;

mod pivot;

use alloc::string::{String, ToString};
use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_scheme::Client;

entry!(main);

const READ: u32 = 1;
const WRITE: u32 = 2;
const CREATE: u32 = 4;
const TRUNC: u32 = 16;

static OPEN_HANDLE: AtomicU32 = AtomicU32::new(0);
static OPEN_ERROR: AtomicU32 = AtomicU32::new(0);

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("vfs-walk-hold: ok");
            0
        }
        Err(message) => {
            println!("vfs-walk-hold: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map".to_string())?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse".to_string())?;
    spawn(
        &initfs,
        "/usr/libexec/initfsd",
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|error| alloc::format!("spawn initfsd: {error:?}"))?;
    wait_scheme("initfs:")?;
    spawn(
        &initfs,
        "/usr/libexec/ramfsd",
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|error| alloc::format!("spawn ramfsd: {error:?}"))?;
    wait_scheme("ramfs:")?;
    raven_rt::thread::spawn(pivot::serve, 0, 64 * 1024)
        .map_err(|error| alloc::format!("pivot provider: {error:?}"))?;
    wait_scheme("pivot:")?;
    let barrier_env = [
        "VFSD_BARRIER_PATH=/tmp/hold/target",
        "VFSD_BARRIER_READY=ramfs:/walk-ready",
        "VFSD_BARRIER_GO=ramfs:/walk-go",
        "VFSD_BARRIER_COUNT=1",
    ];
    spawn(
        &initfs,
        "/usr/libexec/vfsd",
        &SpawnOptions {
            args: &[],
            env: &barrier_env,
        },
    )
    .map_err(|error| alloc::format!("spawn vfsd: {error:?}"))?;
    wait_file()?;

    fs::mount("/tmp/hold", "ramfs:")
        .map_err(|error| alloc::format!("mount hold: {}", error.description()))?;
    let client = Client::new();
    // Create through the provider root; the barrier is armed for the measured vfsd path below.
    let target = client
        .open("ramfs:/target", WRITE | CREATE | TRUNC)
        .map_err(|error| alloc::format!("create target: {}", error.description()))?;
    client
        .write(target, 0, b"held")
        .map_err(|error| alloc::format!("write target: {}", error.description()))?;
    let _ = client.close(target);
    let ready = client
        .open("ramfs:/walk-ready", READ | WRITE | CREATE | TRUNC)
        .map_err(|error| alloc::format!("ready open: {}", error.description()))?;
    let go = client
        .open("ramfs:/walk-go", READ | WRITE | CREATE | TRUNC)
        .map_err(|error| alloc::format!("go open: {}", error.description()))?;
    let worker = raven_rt::thread::spawn(walk_thread, 0, 64 * 1024)
        .map_err(|error| alloc::format!("thread: {}", error.description()))?;

    wait_flag(&client, ready, b'1')?;
    match fs::umount("/tmp/hold") {
        Err(raven_abi::errno::Errno::EBUSY) => {}
        _ => return Err("held walk did not keep the mount EBUSY".to_string()),
    }
    println!("vfs-walk-hold: held ok");
    client
        .pwrite(go, 0, b"1")
        .map_err(|error| alloc::format!("release walk: {}", error.description()))?;
    client
        .pwrite(ready, 0, b"0")
        .map_err(|error| alloc::format!("reset ready: {}", error.description()))?;
    worker
        .join()
        .map_err(|error| alloc::format!("join walk: {}", error.description()))?;
    let code = OPEN_ERROR.load(Ordering::Acquire);
    if code != 0 {
        return Err(alloc::format!("successful walk errno={code}"));
    }
    let opened = Handle(OPEN_HANDLE.load(Ordering::Acquire));
    if opened == Handle::NONE {
        return Err("successful walk installed no descriptor".to_string());
    }
    let mut bytes = [0u8; 4];
    let read = client
        .read(opened, 0, &mut bytes)
        .map_err(|error| alloc::format!("read opened: {}", error.description()))?;
    if read != 4 || &bytes != b"held" {
        return Err(alloc::format!("opened bytes read={read}"));
    }
    match fs::umount("/tmp/hold") {
        Err(raven_abi::errno::Errno::EBUSY) => {}
        _ => return Err("live descriptor did not keep the mount EBUSY".to_string()),
    }
    println!("vfs-walk-hold: lease ok");
    let _ = client.close(opened);
    for _ in 0..4000 {
        match fs::umount("/tmp/hold") {
            Ok(()) => {
                println!("vfs-walk-hold: released ok");
                return pivot::check(&client).map_err(|error| alloc::format!("pivot: {error:?}"));
            }
            Err(raven_abi::errno::Errno::EBUSY) => {
                let _ = raven_rt::nanosleep(1_000_000);
            }
            Err(error) => {
                return Err(alloc::format!("release umount: {}", error.description()));
            }
        }
    }
    Err("mount retained after the final descriptor close".to_string())
}

fn walk_thread(_: usize) {
    match Client::new().open("file:/tmp/hold/target", READ) {
        Ok(handle) => OPEN_HANDLE.store(handle.0, Ordering::Release),
        Err(error) => OPEN_ERROR.store(error.0 as u32, Ordering::Release),
    }
}

fn wait_flag(client: &Client, handle: Handle, expected: u8) -> Result<(), String> {
    for _ in 0..4000 {
        let mut byte = [0u8; 1];
        let read = client
            .pread(handle, 0, &mut byte)
            .map_err(|error| alloc::format!("flag read: {}", error.description()))?;
        if read == 1 && byte[0] == expected {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(1_000_000);
    }
    Err(alloc::format!("walk did not reach {expected}"))
}

fn wait_scheme(scheme: &str) -> Result<(), String> {
    let client = Client::new();
    for _ in 0..4000 {
        if let Ok(handle) = client.open(scheme, READ) {
            let _ = client.close(handle);
            return Ok(());
        }
        let _ = raven_rt::nanosleep(1_000_000);
    }
    Err(alloc::format!("{scheme} timeout"))
}

fn wait_file() -> Result<(), String> {
    let client = Client::new();
    for _ in 0..4000 {
        if let Ok(handle) = client.open("file:/", READ) {
            let _ = client.close(handle);
            return Ok(());
        }
        let _ = raven_rt::nanosleep(1_000_000);
    }
    Err("file scheme timeout".to_string())
}
