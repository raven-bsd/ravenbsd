// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S944 loader-search fixture. It stages `/tmp/s944/s944-main`, the second-directory library
//! and the `$ORIGIN/lib` library, then starts the image through the product spawner. The child
//! prints the two resolved values on the serial console.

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
    "/../../../build/fixtures/loader-search/gen/s944-main"
));
const SEARCH: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../build/fixtures/loader-search/gen/libs944search.so"
));
const ORIGIN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../build/fixtures/loader-search/gen/libs944origin.so"
));

fn make_dir(path: &str) -> bool {
    if raven_rt::fs::mkdir(path, 0o755).is_err() && raven_rt::fs::stat(path).is_err() {
        println!("s944: fixture=fail stage=mkdir path={path}");
        return false;
    }
    true
}

fn write_file(path: &str, bytes: &[u8]) -> bool {
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};
    let scheme = format!("file:{path}");
    let mut file = match raven_rt::fs::open(&scheme, O_WRONLY | O_CREAT | O_TRUNC) {
        Ok(file) => file,
        Err(_) => {
            println!("s944: fixture=fail stage=open path={path}");
            return false;
        }
    };
    let mut done = 0usize;
    while done < bytes.len() {
        let rest = bytes.get(done..).unwrap_or(&[]);
        let chunk = rest.get(..rest.len().min(4096)).unwrap_or(rest);
        match file.write(chunk) {
            Ok(0) => {
                println!("s944: fixture=fail stage=short path={path}");
                return false;
            }
            Ok(written) => done = done.saturating_add(written),
            Err(_) => {
                println!("s944: fixture=fail stage=write path={path}");
                return false;
            }
        }
    }
    if file.close().is_err() {
        println!("s944: fixture=fail stage=close path={path}");
        return false;
    }
    if raven_rt::fs::chmod(path, 0o755).is_err() {
        println!("s944: fixture=fail stage=chmod path={path}");
        return false;
    }
    true
}

fn main(_args: raven_rt::Args) -> i32 {
    for directory in ["/tmp/s944", "/tmp/s944/first", "/tmp/s944/second", "/tmp/s944/lib"] {
        if !make_dir(directory) {
            return 1;
        }
    }
    for (name, bytes) in [
        ("/tmp/s944/s944-main", MAIN),
        ("/tmp/s944/second/libs944search.so", SEARCH),
        ("/tmp/s944/lib/libs944origin.so", ORIGIN),
    ] {
        if !write_file(name, bytes) {
            return 1;
        }
    }
    // The image's DT_RUNPATH names /tmp/s944/first, /tmp/s944/second and $ORIGIN/lib, so the
    // libc.so.1 dependency resolves from the staged initfs copy through the defaults.
    let options = SpawnOptions {
        args: &["/tmp/s944/s944-main"],
        env: &[],
    };
    let mut sys = RtSys;
    let status = match spawn_file_image_with_fdmap_cwd(
        "/tmp/s944/s944-main",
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
    println!("s944: child exit={status}");
    if status != 0 {
        println!("s944: fail exit={status}");
        return 1;
    }
    println!("s944: runner ok");
    0
}
