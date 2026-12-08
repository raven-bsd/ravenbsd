// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S882 loader-trust fixture. It stages a setuid image and a normal image of the same PIE plus
//! two `libs882probe.so` copies, then starts both with `LD_LIBRARY_PATH` naming the attacker
//! directory. The setuid child is secure (`AT_SECURE=1`): its dependency must come from the
//! image's run path, not the environment. The normal child resolves the same dependency from
//! the environment directory. The children announce their constructor and probe value on the
//! serial console; this fixture reports the exit statuses.

#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{RtSys, SpawnOptions, close_handle, spawn_file_image_with_fdmap_cwd, wait_process};

entry!(main);

/// The S882 dynamic test image, built by `build.sh` before this crate is compiled.
const MAIN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s882-loader-trust/gen/s882-main"
));
/// The trusted probe library (ID 1) in `/tmp/s882-trusted`.
const TRUSTED: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s882-loader-trust/gen/libs882probe-trusted.so"
));
/// The attacker probe library (ID 2) in `/tmp/s882-env`.
const ENV: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/s882-loader-trust/gen/libs882probe-env.so"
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

/// Start `path` with the attacker environment and return the child's exit status.
fn run_image(path: &str) -> i32 {
    let options = SpawnOptions {
        args: &[path],
        env: &["LD_LIBRARY_PATH=/tmp/s882-env"],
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
    if raven_rt::fs::mkdir("/tmp/s882-trusted", 0o755).is_err() {
        // A previous boot of the same image may have created it; only a missing directory is
        // fatal, so probe it after the failed create.
        if raven_rt::fs::stat("/tmp/s882-trusted").is_err() {
            println!("s882: fixture=fail stage=mkdir-trusted");
            return 1;
        }
    }
    if raven_rt::fs::mkdir("/tmp/s882-env", 0o755).is_err() && raven_rt::fs::stat("/tmp/s882-env").is_err()
    {
        println!("s882: fixture=fail stage=mkdir-env");
        return 1;
    }
    if !write_file("/tmp/s882-trusted/libs882probe.so", TRUSTED, 0o755, "trusted")
        || !write_file("/tmp/s882-env/libs882probe.so", ENV, 0o755, "env")
    {
        return 1;
    }
    // LD_LIBRARY_PATH is searched before the run path for every dependency, so the attacker
    // directory also needs the image's real libc; copy it from the initfs instead of embedding
    // a second multi-megabyte image in this fixture.
    let libc = match raven_rt::fs::read_to_vec("file:/lib/libc.so.1") {
        Ok(bytes) => bytes,
        Err(_) => {
            println!("s882: fixture=fail stage=read-libc");
            return 1;
        }
    };
    if !write_file("/tmp/s882-env/libc.so.1", &libc, 0o755, "env-libc") {
        return 1;
    }
    if !write_file("/tmp/s882-secure", MAIN, S_ISUID | 0o755, "secure")
        || !write_file("/tmp/s882-ordinary", MAIN, 0o755, "ordinary")
    {
        return 1;
    }
    let secure = run_image("/tmp/s882-secure");
    let ordinary = run_image("/tmp/s882-ordinary");
    println!("s882: secure exit={secure}");
    println!("s882: ordinary exit={ordinary}");
    if secure != 0 || ordinary != 0 {
        println!("s882: fail secure={secure} ordinary={ordinary}");
        return 1;
    }
    println!("s882: ok");
    0
}
