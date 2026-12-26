// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! R05 target process-death cancellation: a child blocks in a held OPEN, the controller kills
//! it, releases vfsd, and the cancelled reply must close the provisional description.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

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

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("vfs-cancel: ok");
            0
        }
        Err(message) => {
            println!("vfs-cancel: fail {message}");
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
    .map_err(|error| format!("spawn initfsd: {error:?}"))?;
    wait_scheme("initfs:")?;
    spawn(
        &initfs,
        "/usr/libexec/ramfsd",
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|error| format!("spawn ramfsd: {error:?}"))?;
    wait_scheme("ramfs:")?;
    let barrier_env = [
        "VFSD_BARRIER_PATH=/tmp/cancel-target",
        "VFSD_BARRIER_READY=ramfs:/cancel-ready",
        "VFSD_BARRIER_GO=ramfs:/cancel-go",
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
    .map_err(|error| format!("spawn vfsd: {error:?}"))?;
    wait_file()?;

    let client = Client::new();
    let _ = client.open("file:/__refs__", READ);
    let target = client
        .open("ramfs:/cancel-target", WRITE | CREATE | TRUNC)
        .map_err(|error| format!("create target: {}", error.description()))?;
    client
        .write(target, 0, b"cancel")
        .map_err(|error| format!("write target: {}", error.description()))?;
    let _ = client.close(target);
    let ready = client
        .open("ramfs:/cancel-ready", READ | WRITE | CREATE)
        .map_err(|error| format!("ready open: {}", error.description()))?;
    let go = client
        .open("ramfs:/cancel-go", WRITE | CREATE | TRUNC)
        .map_err(|error| format!("go open: {}", error.description()))?;
    let child = spawn(
        &initfs,
        "/usr/libexec/vfs-cancel-client",
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|error| format!("spawn client: {error:?}"))?;

    let mut held = false;
    for _ in 0..4000 {
        let mut flag = [0u8; 1];
        let read = client.pread(ready, 0, &mut flag).unwrap_or(0);
        if read == 1 && flag[0] == b'1' {
            held = true;
            break;
        }
        let _ = raven_rt::nanosleep(1_000_000);
    }
    if !held {
        return Err("vfsd did not reach the held open".to_string());
    }
    raven_rt::sys::proc_terminate(child, 9)
        .map_err(|error| format!("kill client: {}", error.description()))?;
    let _ = raven_rt::sys::proc_wait(child);
    let _ = raven_rt::handle_close(child);
    let _ = client.pwrite(go, 0, b"1");
    let _ = client.pwrite(ready, 0, b"0");

    // The next file: request is processed after the cancelled OPEN reply, so its success means
    // vfsd has already run the cleanup for the dead client.
    let root = client
        .open("file:/", READ)
        .map_err(|error| format!("root open: {}", error.description()))?;
    let _ = client.close(root);
    let data = fs::read_to_vec("file:/tmp/cancel-target")
        .map_err(|error| format!("read target: {}", error.description()))?;
    if data != b"cancel" {
        return Err(format!("target bytes {:?}", data));
    }
    let _ = client.open("file:/__refs__", READ);
    println!("vfs-cancel: baseline ok");
    Ok(())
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
    Err(format!("{scheme} timeout"))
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
