// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S1009 dlsym IFUNC/TLS fixture. It stages the dynamic image and its DSO into
//! /tmp/dlsym-ifunc and starts the image through the product spawner. The child prints the
//! public dlsym evidence on the serial console.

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
    "/../../../../build/fixtures/dlsym-ifunc/gen/dlsym-ifunc-main"
));
const DSO: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/dlsym-ifunc/gen/libdlsym-ifunc.so"
));

fn write_file(path: &str, bytes: &[u8]) -> bool {
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};
    let scheme = format!("file:{path}");
    let mut file = match raven_rt::fs::open(&scheme, O_WRONLY | O_CREAT | O_TRUNC) {
        Ok(file) => file,
        Err(_) => {
            println!("dlsym-ifunc: fixture=fail stage=open path={path}");
            return false;
        }
    };
    let mut done = 0usize;
    while done < bytes.len() {
        let rest = bytes.get(done..).unwrap_or(&[]);
        let chunk = rest.get(..rest.len().min(4096)).unwrap_or(rest);
        match file.write(chunk) {
            Ok(0) => {
                println!("dlsym-ifunc: fixture=fail stage=short path={path}");
                return false;
            }
            Ok(written) => done = done.saturating_add(written),
            Err(_) => {
                println!("dlsym-ifunc: fixture=fail stage=write path={path}");
                return false;
            }
        }
    }
    if file.close().is_err() {
        println!("dlsym-ifunc: fixture=fail stage=close path={path}");
        return false;
    }
    if raven_rt::fs::chmod(path, 0o755).is_err() {
        println!("dlsym-ifunc: fixture=fail stage=chmod path={path}");
        return false;
    }
    true
}

fn main(_args: raven_rt::Args) -> i32 {
    if raven_rt::fs::mkdir("/tmp/dlsym-ifunc", 0o755).is_err()
        && raven_rt::fs::stat("/tmp/dlsym-ifunc").is_err()
    {
        println!("dlsym-ifunc: fixture=fail stage=mkdir");
        return 1;
    }
    for (name, bytes) in [
        ("/tmp/dlsym-ifunc/dlsym-ifunc-main", MAIN),
        ("/tmp/dlsym-ifunc/libdlsym-ifunc.so", DSO),
    ] {
        if !write_file(name, bytes) {
            return 1;
        }
    }
    // The main image has DT_RUNPATH /tmp/dlsym-ifunc, so its libc.so.1 lookup probes that
    // directory first; link the initfs library in instead of copying it into the RAM filesystem.
    if raven_rt::fs::symlink("/tmp/dlsym-ifunc/libc.so.1", "/usr/lib/libc.so.1").is_err() {
        println!("dlsym-ifunc: fixture=fail stage=symlink-libc");
        return 1;
    }
    let options = SpawnOptions {
        args: &["/tmp/dlsym-ifunc/dlsym-ifunc-main"],
        env: &[],
    };
    let mut sys = RtSys;
    let status = match spawn_file_image_with_fdmap_cwd(
        "/tmp/dlsym-ifunc/dlsym-ifunc-main",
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
    println!("dlsym-ifunc: child exit={status}");
    if status != 0 {
        println!("dlsym-ifunc: fail exit={status}");
        return 1;
    }
    println!("dlsym-ifunc: runner ok");
    0
}
