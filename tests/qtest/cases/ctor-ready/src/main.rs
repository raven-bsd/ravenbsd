// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S988 constructor-ordering fixture. It stages the dynamic parent, child and DSOs into
//! /tmp/ctor and starts the parent through the product spawner.

#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{
    RtSys, SpawnOptions, close_handle, spawn_file_image_with_fdmap_cwd, wait_process,
};

entry!(main);

const MAIN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/ctor-ready/gen/ctor-main"
));
const CHILD: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/ctor-ready/gen/ctor-child"
));
const START: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/ctor-ready/gen/libctorstart.so"
));
const RACE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/ctor-ready/gen/libctorrace.so"
));

fn write_file(path: &str, bytes: &[u8]) -> bool {
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};
    let scheme = format!("file:{path}");
    let mut file = match raven_rt::fs::open(&scheme, O_WRONLY | O_CREAT | O_TRUNC) {
        Ok(file) => file,
        Err(_) => {
            println!("ctor-runner: fail stage=open path={path}");
            return false;
        }
    };
    let mut done = 0usize;
    while done < bytes.len() {
        let rest = bytes.get(done..).unwrap_or(&[]);
        let chunk = rest.get(..rest.len().min(4096)).unwrap_or(rest);
        match file.write(chunk) {
            Ok(0) => {
                println!("ctor-runner: fail stage=short path={path}");
                return false;
            }
            Ok(written) => done = done.saturating_add(written),
            Err(_) => {
                println!("ctor-runner: fail stage=write path={path}");
                return false;
            }
        }
    }
    if file.close().is_err() {
        println!("ctor-runner: fail stage=close path={path}");
        return false;
    }
    if raven_rt::fs::chmod(path, 0o755).is_err() {
        println!("ctor-runner: fail stage=chmod path={path}");
        return false;
    }
    true
}

fn main(_args: raven_rt::Args) -> i32 {
    if raven_rt::fs::mkdir("/tmp/ctor", 0o755).is_err() && raven_rt::fs::stat("/tmp/ctor").is_err()
    {
        println!("ctor-runner: fail stage=mkdir");
        return 1;
    }
    for (name, bytes) in [
        ("/tmp/ctor/ctor-main", MAIN),
        ("/tmp/ctor/ctor-child", CHILD),
        ("/tmp/ctor/libctorstart.so", START),
        ("/tmp/ctor/libctorrace.so", RACE),
    ] {
        if !write_file(name, bytes) {
            return 1;
        }
    }
    if raven_rt::fs::symlink("/tmp/ctor/libc.so.1", "/usr/lib/libc.so.1").is_err() {
        println!("ctor-runner: fail stage=symlink-libc");
        return 1;
    }
    println!("ctor-runner: staged");
    let options = SpawnOptions {
        args: &["/tmp/ctor/ctor-main"],
        env: &[],
    };
    let mut sys = RtSys;
    let status = match spawn_file_image_with_fdmap_cwd(
        "/tmp/ctor/ctor-main",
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
    println!("ctor-runner: child exit={status}");
    if status != 0 {
        println!("ctor-runner: fail exit={status}");
        return 1;
    }
    println!("ctor-runner: ok");
    0
}
