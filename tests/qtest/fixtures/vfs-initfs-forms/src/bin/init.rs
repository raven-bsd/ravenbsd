// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! R05 read-only initfs `PATH_FINAL` acceptance.
//!
//! Starts `initfsd` and `vfsd`, chroots to the initfs `/sbin`, and exercises the pinned
//! read-only forms: LSTAT keeps the file type, READLINK returns the link target, ACCESS applies
//! the caller's bits, and a path outside the new root is `ENOENT`.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_proto_fs::{Call, CallRequest, CallResponse, S_IFMT, S_IFREG};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_scheme::Client;

entry!(main);

const READ: u32 = 1;

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("vfs-initfs: ok");
            0
        }
        Err(message) => {
            println!("vfs-initfs: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map".to_string())?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse".to_string())?;
    spawn(
        &initfs,
        "/sbin/initfsd",
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|error| format!("spawn initfsd: {error:?}"))?;
    wait_named("initfs:")?;
    spawn(
        &initfs,
        "/sbin/vfsd",
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|error| format!("spawn vfsd: {error:?}"))?;
    wait_scheme()?;

    raven_rt::proc::chroot("/sbin")
        .map_err(|error| format!("chroot: {}", error.description()))?;

    let stat = raven_rt::fs::stat("file:/initfsd")
        .map_err(|error| format!("lstat: {}", error.description()))?;
    if stat.mode & S_IFMT != S_IFREG {
        return Err(format!("initfsd mode={:o}", stat.mode));
    }
    let target =
        raven_rt::fs::readlink("/link").map_err(|error| format!("readlink: {}", error.description()))?;
    if target != "initfsd" {
        return Err(format!("link target {target}"));
    }

    let client = Client::new();
    let root = client
        .open("file:/", READ)
        .map_err(|error| format!("root open: {}", error.description()))?;
    access(&client, root, 4, b"/initfsd", 0)?;
    access(&client, root, 1, b"/ro", -i32::from(Errno::EACCES.0))?;
    let _ = client.close(root);

    if client.open("file:/init", READ) != Err(Errno::ENOENT) {
        return Err("absolute path outside the jail was not ENOENT".to_string());
    }
    if client.open("file:/../init", READ) != Err(Errno::ENOENT) {
        return Err("dotdot path outside the jail was not ENOENT".to_string());
    }
    Ok(())
}

fn access(
    client: &Client,
    root: raven_abi::types::Handle,
    mode: u32,
    path: &[u8],
    expected: i32,
) -> Result<(), String> {
    let request = CallRequest::new(Call::Access { mode, path });
    let mut response = [0u8; 64];
    let length = client
        .call_typed(root, &request, &mut response)
        .map_err(|error| format!("access {:?}: {}", path, error.description()))?;
    match CallResponse::decode(request.op(), &response[..length])
        .map_err(|_| "access response".to_string())?
    {
        CallResponse::Status(status) if status == expected => Ok(()),
        other => Err(format!("access {:?} -> {:?}", path, other)),
    }
}

fn wait_scheme() -> Result<(), String> {
    let client = Client::new();
    let mut last = None;
    for _ in 0..3000 {
        match client.open("file:/", READ) {
            Ok(handle) => {
                let _ = client.close(handle);
                return Ok(());
            }
            Err(error) => last = Some(error),
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("file scheme timeout last={last:?}"))
}

fn wait_named(scheme: &str) -> Result<(), String> {
    let client = Client::new();
    let mut last = None;
    for _ in 0..3000 {
        match client.open(scheme, READ) {
            Ok(handle) => {
                let _ = client.close(handle);
                return Ok(());
            }
            Err(error) => last = Some(error),
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("{scheme} timeout last={last:?}"))
}
