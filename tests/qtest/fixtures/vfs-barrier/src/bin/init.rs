// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! R05 deterministic final-binding replacement barrier.
//!
//! vfsd pauses after resolving the final CHILD for `/tmp/race/target`. A worker thread talks
//! directly to ramfsd: it waits for vfsd's ready flag, renames the target, creates a replacement
//! and writes the release flag. vfsd then sends PATH_FINAL with the stale expected reference and
//! must return ESTALE without changing either inode.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_proto_fs::{Call, CallRequest, CallResponse};
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_scheme::Client;

entry!(main);

const READ: u32 = 1;
const WRITE: u32 = 2;
const CREATE: u32 = 4;
const EXCL: u32 = 8;
const TRUNC: u32 = 16;

struct Peer {
    ready: Handle,
    go: Handle,
    dir: Handle,
    count: usize,
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("vfs-barrier: ok");
            0
        }
        Err(message) => {
            println!("vfs-barrier: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map".to_string())?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse".to_string())?;
    let count = initfs
        .get("/etc/barrier-count")
        .and_then(|entry| core::str::from_utf8(entry.data).ok())
        .and_then(|text| text.trim().parse::<usize>().ok())
        .ok_or_else(|| "barrier count".to_string())?;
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
    let count_env = format!("VFSD_BARRIER_COUNT={count}");
    let barrier_env = [
        "VFSD_BARRIER_PATH=/tmp/race/target",
        "VFSD_BARRIER_READY=ramfs:/race/ready",
        "VFSD_BARRIER_GO=ramfs:/race/go",
        count_env.as_str(),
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

    fs::mkdir("/tmp/race", 0o755)
        .map_err(|error| format!("mkdir race: {}", error.description()))?;
    // Create the target directly on ramfs: the barrier is already armed for this path and must
    // only catch the raced chmod, not this setup open.
    let client = Client::new();
    let target = client
        .open("ramfs:/race/target", WRITE | CREATE | TRUNC)
        .map_err(|error| format!("create target: {}", error.description()))?;
    client
        .write(target, 0, b"old")
        .map_err(|error| format!("write target: {}", error.description()))?;
    let _ = client.close(target);
    let ready = client
        .open("ramfs:/race/ready", READ | WRITE | CREATE)
        .map_err(|error| format!("ready open: {}", error.description()))?;
    let go = client
        .open("ramfs:/race/go", WRITE | CREATE | TRUNC)
        .map_err(|error| format!("go open: {}", error.description()))?;
    let dir = client
        .open("ramfs:/race", READ)
        .map_err(|error| format!("race dir open: {}", error.description()))?;
    let peer = Box::into_raw(Box::new(Peer {
        ready,
        go,
        dir,
        count,
    })) as usize;
    let worker = raven_rt::thread::spawn(peer_thread, peer, 64 * 1024)
        .map_err(|error| format!("thread: {}", error.description()))?;

    let root = client
        .open("file:/", READ)
        .map_err(|error| format!("root open: {}", error.description()))?;
    let request = CallRequest::new(Call::Chmod {
        mode: 0o600,
        path: b"/tmp/race/target",
    });
    let mut response = [0u8; 64];
    let result = client.call_typed(root, &request, &mut response);
    let _ = client.close(root);
    worker.join().map_err(|error| format!("join: {}", error.description()))?;
    if count == 1 {
        match result {
            Err(error) => return Err(format!("race chmod: {}", error.description())),
            Ok(length) => match CallResponse::decode(request.op(), &response[..length])
                .map_err(|_| "race response decode".to_string())?
            {
                CallResponse::Status(0) => {}
                other => return Err(format!("race chmod status {other:?}")),
            },
        }
        let saved = fs::read_to_vec("file:/tmp/race/saved")
            .map_err(|error| format!("read saved: {}", error.description()))?;
        let new = fs::read_to_vec("file:/tmp/race/target")
            .map_err(|error| format!("read target: {}", error.description()))?;
        let saved_stat = fs::stat("file:/tmp/race/saved")
            .map_err(|error| format!("stat saved: {}", error.description()))?;
        let new_stat = fs::stat("file:/tmp/race/target")
            .map_err(|error| format!("stat target: {}", error.description()))?;
        if saved != b"old" || new != b"new" {
            return Err(format!("race bytes saved={saved:?} new={new:?}"));
        }
        if saved_stat.mode & 0o777 != 0o644 || new_stat.mode & 0o777 != 0o600 {
            return Err(format!(
                "race modes saved={:o} new={:o}",
                saved_stat.mode & 0o777,
                new_stat.mode & 0o777
            ));
        }
        println!("vfs-barrier: recovery ok");
    } else {
        let denied = match &result {
            Err(Errno::EAGAIN) => true,
            Ok(length) => match CallResponse::decode(request.op(), &response[..*length])
                .map_err(|_| "race response decode".to_string())?
            {
                CallResponse::Status(status) if status == -i32::from(Errno::EAGAIN.0) => true,
                _ => false,
            },
            Err(_) => false,
        };
        if !denied {
            return Err(format!("double race did not return EAGAIN: {result:?}"));
        }
        let saved = fs::read_to_vec("file:/tmp/race/saved")
            .map_err(|error| format!("read saved: {}", error.description()))?;
        let saved2 = fs::read_to_vec("file:/tmp/race/saved2")
            .map_err(|error| format!("read saved2: {}", error.description()))?;
        let new = fs::read_to_vec("file:/tmp/race/target")
            .map_err(|error| format!("read target: {}", error.description()))?;
        if saved != b"old" || saved2 != b"new" || new != b"new" {
            return Err(format!(
                "double race bytes saved={saved:?} saved2={saved2:?} new={new:?}"
            ));
        }
        for path in ["/tmp/race/saved", "/tmp/race/saved2", "/tmp/race/target"] {
            let stat = fs::stat(&format!("file:{path}"))
                .map_err(|error| format!("stat {path}: {}", error.description()))?;
            if stat.mode & 0o777 != 0o644 {
                return Err(format!("double race mode {path}={:o}", stat.mode & 0o777));
            }
        }
        println!("vfs-barrier: eagain ok");
    }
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

fn peer_thread(arg: usize) {
    let peer = unsafe { Box::from_raw(arg as *mut Peer) };
    let client = Client::new();
    for round in 0..peer.count {
        let mut seen = false;
        for _ in 0..4000 {
            let mut flag = [0u8; 1];
            let read = client.pread(peer.ready, 0, &mut flag).unwrap_or(0);
            if read == 1 && flag[0] == b'1' {
                seen = true;
                break;
            }
            let _ = raven_rt::nanosleep(1_000_000);
        }
        if !seen {
            return;
        }
        let destination: &[u8] = if round == 0 { b"saved" } else { b"saved2" };
        let rename = CallRequest::new(Call::Rename {
            from: b"target",
            to: destination,
        });
        let mut response = [0u8; 64];
        let _ = client.call_typed(peer.dir, &rename, &mut response);
        if let Ok(handle) = client.open("ramfs:/race/target", WRITE | CREATE | EXCL) {
            let _ = client.write(handle, 0, b"new");
            let _ = client.close(handle);
        }
        println!("vfs-barrier: replaced {round}");
        let _ = client.pwrite(peer.go, 0, b"1");
        let _ = client.pwrite(peer.ready, 0, b"0");
    }
}
