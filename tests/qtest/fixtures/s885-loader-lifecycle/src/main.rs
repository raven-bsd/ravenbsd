// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S885 loader lifecycle fixture. It stages the dynamic image and its DSOs into /tmp/s885 and
//! starts the image through the product spawner. The child prints the callback, rollback,
//! initialiser-order and sparse-slot evidence on the serial console.

#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{RtSys, SpawnOptions, close_handle, spawn_file_image_with_fdmap_cwd, wait_process};

entry!(main);

const MAIN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s885-loader-lifecycle/gen/s885-main"
));
const DEP: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s885-loader-lifecycle/gen/libs885dep.so"
));
const ROOT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s885-loader-lifecycle/gen/libs885root.so"
));
const CTOR: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s885-loader-lifecycle/gen/libs885ctor.so"
));
const RETRY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s885-loader-lifecycle/gen/libs885retry.so"
));
const A: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s885-loader-lifecycle/gen/libs885a.so"
));
const B: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s885-loader-lifecycle/gen/libs885b.so"
));
const BROKEN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s885-loader-lifecycle/gen/libs885broken.so"
));

fn write_file(path: &str, bytes: &[u8]) -> bool {
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};
    let scheme = format!("file:{path}");
    let mut file = match raven_rt::fs::open(&scheme, O_WRONLY | O_CREAT | O_TRUNC) {
        Ok(file) => file,
        Err(_) => {
            println!("s885: fixture=fail stage=open path={path}");
            return false;
        }
    };
    let mut done = 0usize;
    while done < bytes.len() {
        let rest = bytes.get(done..).unwrap_or(&[]);
        let chunk = rest.get(..rest.len().min(4096)).unwrap_or(rest);
        match file.write(chunk) {
            Ok(0) => {
                println!("s885: fixture=fail stage=short path={path}");
                return false;
            }
            Ok(written) => done = done.saturating_add(written),
            Err(_) => {
                println!("s885: fixture=fail stage=write path={path}");
                return false;
            }
        }
    }
    if file.close().is_err() {
        println!("s885: fixture=fail stage=close path={path}");
        return false;
    }
    if raven_rt::fs::chmod(path, 0o755).is_err() {
        println!("s885: fixture=fail stage=chmod path={path}");
        return false;
    }
    true
}

fn main(_args: raven_rt::Args) -> i32 {
    if raven_rt::fs::mkdir("/tmp/s885", 0o755).is_err() && raven_rt::fs::stat("/tmp/s885").is_err() {
        println!("s885: fixture=fail stage=mkdir");
        return 1;
    }
    for (name, bytes) in [
        ("/tmp/s885/s885-main", MAIN),
        ("/tmp/s885/libs885dep.so", DEP),
        ("/tmp/s885/libs885root.so", ROOT),
        ("/tmp/s885/libs885ctor.so", CTOR),
        ("/tmp/s885/libs885retry.so", RETRY),
        ("/tmp/s885/libs885a.so", A),
        ("/tmp/s885/libs885b.so", B),
        ("/tmp/s885/libs885broken.so", BROKEN),
    ] {
        if !write_file(name, bytes) {
            return 1;
        }
    }
    // The main image has DT_RUNPATH /tmp/s885, so its libc.so.1 lookup probes that directory
    // first; link the initfs library in instead of copying 3 MiB into the RAM filesystem.
    if raven_rt::fs::symlink("/tmp/s885/libc.so.1", "/usr/lib/libc.so.1").is_err() {
        println!("s885: fixture=fail stage=symlink-libc");
        return 1;
    }
    let options = SpawnOptions {
        args: &["/tmp/s885/s885-main"],
        env: &[],
    };
    let mut sys = RtSys;
    let status = match spawn_file_image_with_fdmap_cwd(
        "/tmp/s885/s885-main",
        &options,
        b"/",
        &[],
        false,
        &mut sys,
    ) {
        Ok(handle) => {
            let status = wait_process(handle.0).unwrap_or(-1);
            let _ = close_handle(handle.0);
            status
        }
        Err(_) => -1,
    };
    println!("s885: child exit={status}");
    if status != 0 {
        println!("s885: fail exit={status}");
        return 1;
    }
    println!("s885: runner ok");
    0
}
