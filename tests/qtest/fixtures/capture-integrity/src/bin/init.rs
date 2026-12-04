// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S788 capture-integrity controller: server, hostile client matrix, death/cancel rows.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_capture_integrity::{O_RDWR, call, close, map_initfs_image, nanosleep, open, proc_wait};
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys::proc_terminate;

entry!(main);

const SERVER: &str = "/server";
const CLIENT: &str = "/client";
const RETRIES: usize = 2000;

fn open_retry(path: &str) -> Result<Handle, Errno> {
    let mut attempt = 0usize;
    while attempt < RETRIES {
        match open(path, O_RDWR) {
            Ok(handle) => return Ok(handle),
            Err(Errno::ENOENT) => {
                let _ = raven_capture_integrity::nanosleep(1_000_000);
                attempt = attempt.saturating_add(1);
            }
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

fn spawn_child(initfs: &Initfs<'_>, path: &str) -> Result<Handle, Errno> {
    spawn_child_args(initfs, path, &[])
}

fn spawn_child_args(initfs: &Initfs<'_>, path: &str, args: &[&str]) -> Result<Handle, Errno> {
    let options = SpawnOptions { args, env: &[] };
    match spawn(initfs, path, &options) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            println!("ci: spawn {} failed: {:?}", path, error);
            Err(Errno::EIO)
        }
    }
}

fn wait_ok(child: Handle) -> bool {
    matches!(proc_wait(child), Ok(0))
}

fn main(_args: raven_rt::Args) -> i32 {
    let image = match map_initfs_image() {
        Ok(image) => image,
        Err(_) => {
            println!("ci: initfs map failed");
            return 1;
        }
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("ci: initfs parse failed");
            return 1;
        }
    };
    let _server = match spawn_child(&initfs, SERVER) {
        Ok(handle) => handle,
        Err(_) => {
            println!("ci: server spawn failed");
            return 1;
        }
    };
    let control = match open_retry("ci:ping") {
        Ok(handle) => handle,
        Err(_) => {
            println!("ci: server did not register");
            return 1;
        }
    };

    let client = match spawn_child(&initfs, CLIENT) {
        Ok(handle) => handle,
        Err(_) => {
            println!("ci: client spawn failed");
            return 1;
        }
    };
    if !wait_ok(client) {
        println!("ci: client matrix failed");
        return 1;
    }

    // Client death with a capture in flight: the server still holds the request; the kernel
    // must fail it and release the capture without touching the dead address space.
    let victim = match spawn_child_args(&initfs, CLIENT, &["client", "victim"]) {
        Ok(handle) => handle,
        Err(_) => {
            println!("ci: victim spawn failed");
            return 1;
        }
    };
    // Kill the victim in the same window as the server reply: one terminal result must win.
    let _ = nanosleep(45_000_000);
    let _ = proc_terminate(victim, 137);
    let _ = proc_wait(victim);
    let _ = nanosleep(200_000_000);
    if call(control, b"alive", None).is_err() {
        println!("ci: server died with the victim");
        return 1;
    }
    println!("ci: death ok");

    // Process exit with a queued one-way CLOSE while the server is paused.
    let cancel = match spawn_child_args(&initfs, CLIENT, &["client", "cancel"]) {
        Ok(handle) => handle,
        Err(_) => {
            println!("ci: cancel spawn failed");
            return 1;
        }
    };
    if !wait_ok(cancel) {
        println!("ci: cancel client failed");
        return 1;
    }
    let _ = nanosleep(300_000_000);
    if call(control, b"alive", None).is_err() {
        println!("ci: server died with the cancel");
        return 1;
    }
    println!("ci: cancel ok");

    // The server must still answer after the client death and cancellation rows.
    if call(control, b"alive", None).is_err() {
        println!("ci: server did not survive");
        return 1;
    }
    let _ = close(control);
    println!("ci: matrix ok");
    0
}
