// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S1016 tz-privileged fixture. It writes the attacker TZif file and two copies of the static C
//! probe into /tmp - one setuid (AT_SECURE=1) and one ordinary (AT_SECURE=0) - and starts both
//! through the product spawner with `TZ` naming the attacker zone. The secure child must refuse
//! the untrusted path and fall back to UTC; the ordinary child must load it. The fixture reports
//! the child exit statuses; each child asserts the contract on its own transcript.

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

/// The static C probe, built by `build.sh` before this crate is compiled.
const PROBE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/tz-privileged/gen/tz-privileged"
));

/// A minimal TZif v1 image: one fixed type at +02:00 whose abbreviation is `EVL`. 44-byte
/// header (version 0, no counts except one type and four abbreviation bytes), one `ttinfo`,
/// then `EVL\0`.
const ATTACKER_ZONE: &[u8] = &[
    0x54, 0x5a, 0x69, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x1c, 0x20,
    0x00, 0x00, 0x45, 0x56, 0x4c, 0x00,
];

const ZONE_DIR: &str = "/tmp/tz-privileged";
const ZONE_PATH: &str = "/tmp/tz-privileged/attacker.zone";
const SECURE_PATH: &str = "/tmp/tz-privileged/secure";
const ORDINARY_PATH: &str = "/tmp/tz-privileged/ordinary";
const S_ISUID: u32 = 0o4000;

/// Write one file and set its final mode; a failure prints the exact operation and stage.
fn write_file(path: &str, bytes: &[u8], mode: u32, label: &str) -> bool {
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};
    let scheme = format!("file:{path}");
    let mut file = match raven_rt::fs::open(&scheme, O_WRONLY | O_CREAT | O_TRUNC) {
        Ok(file) => file,
        Err(error) => {
            println!("tz-privileged: fail stage={label}-open error={error:?}");
            return false;
        }
    };
    let mut done = 0usize;
    while done < bytes.len() {
        let rest = bytes.get(done..).unwrap_or(&[]);
        let chunk = rest.get(..rest.len().min(4096)).unwrap_or(rest);
        match file.write(chunk) {
            Ok(0) => {
                println!("tz-privileged: fail stage={label}-short");
                return false;
            }
            Ok(written) => done = done.saturating_add(written),
            Err(_) => {
                println!("tz-privileged: fail stage={label}-write");
                return false;
            }
        }
    }
    if file.close().is_err() {
        println!("tz-privileged: fail stage={label}-close");
        return false;
    }
    if raven_rt::fs::chmod(path, mode).is_err() {
        println!("tz-privileged: fail stage={label}-chmod");
        return false;
    }
    true
}

/// Start `path` with the attacker zone in `TZ` and return the child's exit status.
fn run_image(path: &str, label: &str) -> i32 {
    let options = SpawnOptions {
        args: &[path, label],
        env: &["TZ=/tmp/tz-privileged/attacker.zone"],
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
    if raven_rt::fs::mkdir(ZONE_DIR, 0o755).is_err() && raven_rt::fs::stat(ZONE_DIR).is_err() {
        println!("tz-privileged: fail stage=mkdir");
        return 1;
    }
    if !write_file(ZONE_PATH, ATTACKER_ZONE, 0o644, "zone")
        || !write_file(SECURE_PATH, PROBE, S_ISUID | 0o755, "secure")
        || !write_file(ORDINARY_PATH, PROBE, 0o755, "ordinary")
    {
        return 1;
    }
    let secure = run_image(SECURE_PATH, "secure");
    let ordinary = run_image(ORDINARY_PATH, "ordinary");
    println!("tz-privileged: secure exit={secure}");
    println!("tz-privileged: ordinary exit={ordinary}");
    if secure != 0 || ordinary != 0 {
        println!("tz-privileged: fail secure={secure} ordinary={ordinary}");
        return 1;
    }
    println!("tz-privileged: ok");
    0
}
