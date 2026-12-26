// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S993 end-to-end `O_SYNC`/`O_DSYNC` writes.
//!
//! Starts `initfsd`, `ramfsd` and `vfsd`, then drives the real `Platform` against a ramfs
//! file. A successful write on an `O_SYNC` or `O_DSYNC` descriptor issues the provider
//! completion request before returning; the fixture checks the returned bytes and content,
//! including the positional write path. The provider-request ordering itself is pinned by the
//! host test `sync_write_requests_provider_flush`.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;

use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{O_CREAT, O_DSYNC, O_RDONLY, O_SYNC, O_TRUNC, O_WRONLY};
use raven_libc_platform::{Platform, RealSys};
use raven_libc_sys::sys;
use raven_proto_fs::OpenFlags;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};

entry!(main);

const PATH: &[u8] = b"/tmp/sync-write.dat";

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("sync-write: ok");
            0
        }
        Err(message) => {
            println!("sync-write: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    start_services()?;
    println!("sync-write: start");

    let platform = Platform::new(RealSys);
    let _ = platform.unlink(PATH);

    write_and_check(
        &platform,
        (O_CREAT | O_TRUNC | O_WRONLY | O_SYNC) as u32,
        b"sync",
    )?;
    println!("sync-write: osync ok");

    write_and_check(
        &platform,
        (O_CREAT | O_TRUNC | O_WRONLY | O_DSYNC) as u32,
        b"dsync",
    )?;
    println!("sync-write: odsync ok");

    // A positional write uses the same donor write path with an explicit offset.
    let fd = platform
        .open(PATH, (O_WRONLY | O_SYNC) as u32, 0)
        .map_err(|error| format!("open pwrite: {}", error.description()))?;
    let written = platform
        .pwrite(fd, b"P", 0)
        .map_err(|error| format!("pwrite: {}", error.description()))?;
    if written != 1 {
        return Err(String::from("pwrite returned a short write"));
    }
    platform
        .close(fd)
        .map_err(|error| format!("close pwrite: {}", error.description()))?;
    let content = read_all(&platform)?;
    if content != b"Psync" {
        return Err(String::from("pwrite content mismatch"));
    }
    println!("sync-write: pwrite ok");

    let _ = platform.unlink(PATH);
    Ok(())
}

fn write_and_check(platform: &Platform<RealSys>, flags: u32, data: &[u8]) -> Result<(), String> {
    let fd = platform
        .open(PATH, flags, 0o644)
        .map_err(|error| format!("open: {}", error.description()))?;
    let written = platform
        .write(fd, data)
        .map_err(|error| format!("write: {}", error.description()))?;
    if written != data.len() {
        return Err(String::from("write returned a short write"));
    }
    platform
        .close(fd)
        .map_err(|error| format!("close: {}", error.description()))?;
    let content = read_all(platform)?;
    if content != data {
        return Err(String::from("content mismatch"));
    }
    Ok(())
}

fn read_all(platform: &Platform<RealSys>) -> Result<alloc::vec::Vec<u8>, String> {
    let fd = platform
        .open(PATH, O_RDONLY as u32, 0)
        .map_err(|error| format!("open read: {}", error.description()))?;
    let mut buffer = alloc::vec![0u8; 64];
    let count = platform
        .read(fd, &mut buffer)
        .map_err(|error| format!("read: {}", error.description()))?;
    platform
        .close(fd)
        .map_err(|error| format!("close read: {}", error.description()))?;
    buffer.truncate(count);
    Ok(buffer)
}

fn start_services() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| String::from("initfs map"))?;
    let initfs = Initfs::parse(image).map_err(|_| String::from("initfs parse"))?;
    for path in ["/usr/libexec/initfsd", "/usr/libexec/ramfsd", "/usr/libexec/vfsd"] {
        spawn(
            &initfs,
            path,
            &SpawnOptions {
                args: &[],
                env: &[],
            },
        )
        .map_err(|_| format!("spawn {path}"))?;
        let scheme = match path {
            "/usr/libexec/initfsd" => "initfs:",
            "/usr/libexec/ramfsd" => "ramfs:",
            _ => "file:",
        };
        wait_scheme(scheme)?;
    }
    println!("sync-write: services ok");
    Ok(())
}

fn wait_scheme(scheme: &str) -> Result<(), String> {
    for _ in 0..3000 {
        if sys::open(scheme.as_bytes(), u32::from(OpenFlags::READ.to_wire()), 0).is_ok() {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("scheme {scheme} timeout"))
}
