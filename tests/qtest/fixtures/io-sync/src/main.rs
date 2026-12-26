// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VF11 end-to-end truthful sync.
//!
//! Starts real UFS plus one provider that reports an in-band `EIO` and one that counts syncs.
//! Checks that `fsync(fd)` stays on the descriptor, that global `sync` preserves the first
//! error while still visiting the later provider, and that synced bytes survive a remount.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::string::ToString;

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{O_CREAT, O_RDONLY, O_RDWR, O_TRUNC};
use raven_libc_platform::{Platform, RealSys};
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_scheme::Client;

entry!(main);

const PATH: &[u8] = b"/ufs/sync.bin";
const DATA: &[u8] = b"durable\n";

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("io-sync: ok");
            0
        }
        Err(message) => {
            println!("io-sync: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    start_services()?;
    println!("io-sync: services ok");

    fs::mount("/failsync", "failsync:")
        .map_err(|error| format!("mount failsync: {}", error.description()))?;
    fs::mount("/countsync", "countsync:")
        .map_err(|error| format!("mount countsync: {}", error.description()))?;
    let platform = Platform::new(RealSys);
    descriptor_sync(&platform)?;
    global_sync(&platform)?;
    persistence(&platform)?;
    Ok(())
}

fn start_services() -> Result<(), String> {
    let image =
        raven_rt::map_initfs().map_err(|error| format!("initfs map: {}", error.description()))?;
    let initfs = Initfs::parse(image).map_err(|error| format!("initfs parse: {error:?}"))?;
    for path in ["/usr/libexec/initfsd", "/usr/libexec/ramfsd"] {
        spawn_service(&initfs, path)?;
    }
    wait_scheme("initfs:")?;
    wait_scheme("ramfs:")?;
    spawn_service(&initfs, "/usr/libexec/blockd")?;
    wait_scheme("block:")?;
    spawn_service(&initfs, "/usr/libexec/fsd-ufs")?;
    wait_scheme("ufs:")?;
    spawn_service(&initfs, "/usr/libexec/sync-fail")?;
    wait_scheme("failsync:")?;
    spawn_service(&initfs, "/usr/libexec/sync-count")?;
    wait_scheme("countsync:")?;
    spawn_service(&initfs, "/usr/libexec/vfsd")?;
    wait_scheme("file:")?;
    Ok(())
}

/// Spawn one initfs program, waiting for the kernel's entropy pool to qualify.
fn spawn_service(initfs: &Initfs<'_>, path: &str) -> Result<(), String> {
    for _ in 0..600 {
        match spawn(
            initfs,
            path,
            &SpawnOptions {
                args: &[],
                env: &[],
            },
        ) {
            Ok(_) => return Ok(()),
            Err(SpawnError::Sys(Errno::EAGAIN)) => {
                let _ = raven_rt::nanosleep(10_000_000);
            }
            Err(error) => return Err(format!("spawn {path}: {error:?}")),
        }
    }
    Err(format!("spawn {path}: entropy timeout"))
}

fn wait_scheme(scheme: &str) -> Result<(), String> {
    let client = Client::new();
    for _ in 0..6000 {
        if client.open(scheme, 1).is_ok() {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("scheme {scheme} timeout"))
}

fn sync_count(platform: &Platform<RealSys>) -> Result<u64, String> {
    let fd = platform
        .open(b"/countsync/count", O_RDONLY as u32, 0)
        .map_err(|error| format!("open count: {}", error.description()))?;
    let mut buffer = [0u8; 24];
    let read = platform
        .read(fd, &mut buffer)
        .map_err(|error| format!("count read: {}", error.description()))?;
    let _ = platform.close(fd);
    let text = core::str::from_utf8(&buffer[..read]).map_err(|_| "count text".to_string())?;
    text.parse::<u64>()
        .map_err(|_| format!("count parse {text}"))
}

fn descriptor_sync(platform: &Platform<RealSys>) -> Result<(), String> {
    let _ = platform.unlink(PATH);
    let fd = platform
        .open(PATH, (O_RDWR | O_CREAT | O_TRUNC) as u32, 0o644)
        .map_err(|error| format!("open data: {}", error.description()))?;
    if platform
        .write(fd, DATA)
        .map_err(|error| format!("write data: {}", error.description()))?
        != DATA.len()
    {
        return Err(String::from("short data write"));
    }
    platform
        .fsync(fd)
        .map_err(|error| format!("fsync: {}", error.description()))?;
    let count = sync_count(platform)?;
    if count != 0 {
        return Err(format!("fsync flushed another provider {count} times"));
    }
    let _ = platform.close(fd);
    println!("io-sync: descriptor scope ok");
    Ok(())
}

fn global_sync(platform: &Platform<RealSys>) -> Result<(), String> {
    match platform.sync() {
        Err(Errno::EIO) => {}
        other => return Err(format!("global sync returned {other:?}")),
    }
    let after_failure = sync_count(platform)?;
    if after_failure == 0 {
        return Err(String::from("global sync stopped after the first failure"));
    }
    println!("io-sync: global first failure and continuation ok");

    fs::umount("/failsync").map_err(|error| format!("umount failsync: {}", error.description()))?;
    platform
        .sync()
        .map_err(|error| format!("second global sync: {}", error.description()))?;
    let after_removal = sync_count(platform)?;
    if after_removal <= after_failure {
        return Err(format!(
            "second sync did not reach the provider {after_failure}->{after_removal}"
        ));
    }
    println!("io-sync: global retry ok");
    Ok(())
}

fn persistence(platform: &Platform<RealSys>) -> Result<(), String> {
    let fd = platform
        .open(PATH, O_RDONLY as u32, 0)
        .map_err(|error| format!("reopen: {}", error.description()))?;
    let mut buffer = [0u8; 16];
    let read = platform
        .read(fd, &mut buffer)
        .map_err(|error| format!("readback: {}", error.description()))?;
    let _ = platform.close(fd);
    if &buffer[..read] != DATA {
        return Err(format!("readback {read} bytes"));
    }
    fs::umount("/ufs").map_err(|error| format!("umount ufs: {}", error.description()))?;
    fs::mount("/ufs", "ufs:").map_err(|error| format!("remount ufs: {}", error.description()))?;
    let fd = platform
        .open(PATH, O_RDONLY as u32, 0)
        .map_err(|error| format!("remount open: {}", error.description()))?;
    let mut buffer = [0u8; 16];
    let read = platform
        .read(fd, &mut buffer)
        .map_err(|error| format!("remount read: {}", error.description()))?;
    let _ = platform.close(fd);
    if &buffer[..read] != DATA {
        return Err(format!("remount readback {read} bytes"));
    }
    println!("io-sync: remount persistence ok");
    Ok(())
}
