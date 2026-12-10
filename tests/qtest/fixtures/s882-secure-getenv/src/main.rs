// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S882 secure-getenv fixture. It stages the C probe four times: statically linked and
//! dynamically linked (shipped interpreter and libc.so.1), each with and without the setuid bit,
//! and starts all four through the product spawner with `S882_TAG=visible` in the environment.
//! The setuid children are secure (`AT_SECURE=1`): `getauxval(AT_SECURE)` reports 1 and
//! `secure_getenv` returns NULL while `getenv` still sees the variable. The ordinary children
//! report 0 and `secure_getenv` returns the value. Every child re-checks the captured state
//! after `setenv`/`unsetenv` and announces its observations on the serial console; the exit
//! status is the assertion result, which this fixture reports.

#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{RtSys, SpawnOptions, close_handle, spawn_file_image_with_fdmap_cwd, wait_process};

entry!(main);

/// The static C probe, built by `build.sh` before this crate is compiled.
const PROBE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s882-secure-getenv/gen/s882-secure-getenv"
));
/// The dynamic C probe: the same source through the shipped interpreter and libc.so.1.
const PROBE_DYNAMIC: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s882-secure-getenv/gen/s882-secure-getenv-dynamic"
));

const S_ISUID: u32 = 0o4000;

/// Write one file and set its final mode; a failure prints the exact operation and stage.
fn write_file(path: &str, bytes: &[u8], mode: u32, label: &str) -> bool {
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};
    let scheme = format!("file:{path}");
    let mut file = match raven_rt::fs::open(&scheme, O_WRONLY | O_CREAT | O_TRUNC) {
        Ok(file) => file,
        Err(error) => {
            println!("s882: fixture=fail stage={label}-open error={error:?}");
            return false;
        }
    };
    let mut done = 0usize;
    while done < bytes.len() {
        let rest = bytes.get(done..).unwrap_or(&[]);
        let chunk = rest.get(..rest.len().min(4096)).unwrap_or(rest);
        match file.write(chunk) {
            Ok(0) => {
                println!("s882: fixture=fail stage={label}-short");
                return false;
            }
            Ok(written) => done = done.saturating_add(written),
            Err(_) => {
                println!("s882: fixture=fail stage={label}-write");
                return false;
            }
        }
    }
    if file.close().is_err() {
        println!("s882: fixture=fail stage={label}-close");
        return false;
    }
    if raven_rt::fs::chmod(path, mode).is_err() {
        println!("s882: fixture=fail stage={label}-chmod");
        return false;
    }
    true
}

/// Start `path` with the shared environment and return the child's exit status.
fn run_image(path: &str, label: &str) -> i32 {
    let options = SpawnOptions {
        args: &[path, label],
        env: &["S882_TAG=visible"],
    };
    let mut sys = RtSys;
    match spawn_file_image_with_fdmap_cwd(path, &options, b"/", &[], false, &mut sys) {
        Ok(handle) => {
            let status = wait_process(handle.0).unwrap_or(-1);
            let _ = close_handle(handle.0);
            status
        }
        Err(_) => -1,
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    if !write_file("/tmp/s882-secure", PROBE, S_ISUID | 0o755, "secure")
        || !write_file("/tmp/s882-ordinary", PROBE, 0o755, "ordinary")
        || !write_file(
            "/tmp/s882-dynamic-secure",
            PROBE_DYNAMIC,
            S_ISUID | 0o755,
            "dynamic-secure",
        )
        || !write_file(
            "/tmp/s882-dynamic-ordinary",
            PROBE_DYNAMIC,
            0o755,
            "dynamic-ordinary",
        )
    {
        return 1;
    }
    let secure = run_image("/tmp/s882-secure", "secure");
    let ordinary = run_image("/tmp/s882-ordinary", "ordinary");
    let dynamic_secure = run_image("/tmp/s882-dynamic-secure", "dynamic-secure");
    let dynamic_ordinary = run_image("/tmp/s882-dynamic-ordinary", "dynamic-ordinary");
    println!("s882: secure exit={secure}");
    println!("s882: ordinary exit={ordinary}");
    println!("s882: dynamic-secure exit={dynamic_secure}");
    println!("s882: dynamic-ordinary exit={dynamic_ordinary}");
    if secure != 0 || ordinary != 0 || dynamic_secure != 0 || dynamic_ordinary != 0 {
        println!(
            "s882: fail secure={secure} ordinary={ordinary} dynamic-secure={dynamic_secure} dynamic-ordinary={dynamic_ordinary}"
        );
        return 1;
    }
    println!("s882: ok");
    0
}
