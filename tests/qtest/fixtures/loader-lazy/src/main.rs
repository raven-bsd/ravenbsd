// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! VF01 loader-lazy fixture. It stages `/tmp/vf01/lazy-main` and its lazy DSO, starts the image
//! with `LD_DEBUG=files`, and reports the child exit status.

#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use raven_rt::entry;
use raven_rt::println;
#[cfg(not(feature = "ufs"))]
use raven_rt::spawn::{
    RtSys, SpawnOptions, close_handle, spawn_file_image_with_fdmap_cwd, wait_process,
};

entry!(main);

const MAIN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/loader-lazy/gen/lazy-main"
));
const DSO: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../build/fixtures/loader-lazy/gen/libvf01lazy.so"
));
const DIRECTORY: &str = env!("RAVEN_VF01_DIR");
const MAIN_PATH: &str = concat!(env!("RAVEN_VF01_DIR"), "/lazy-main");
const DSO_PATH: &str = concat!(env!("RAVEN_VF01_DIR"), "/libvf01lazy.so");

fn make_dir(path: &str) -> bool {
    if raven_rt::fs::mkdir(path, 0o755).is_err() && raven_rt::fs::stat(path).is_err() {
        println!("vf01: fixture=fail stage=mkdir path={path}");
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
            println!("vf01: fixture=fail stage=open path={path}");
            return false;
        }
    };
    let mut done = 0usize;
    while done < bytes.len() {
        let rest = bytes.get(done..).unwrap_or(&[]);
        let chunk = rest.get(..rest.len().min(64 * 1024)).unwrap_or(rest);
        match file.write(chunk) {
            Ok(0) => {
                println!("vf01: fixture=fail stage=short path={path}");
                return false;
            }
            Ok(written) => done = done.saturating_add(written),
            Err(_) => {
                println!("vf01: fixture=fail stage=write path={path}");
                return false;
            }
        }
    }
    if file.close().is_err() {
        println!("vf01: fixture=fail stage=close path={path}");
        return false;
    }
    if raven_rt::fs::chmod(path, 0o755).is_err() {
        println!("vf01: fixture=fail stage=chmod path={path}");
        return false;
    }
    true
}

fn main(_args: raven_rt::Args) -> i32 {
    #[cfg(feature = "ufs")]
    if let Err(error) = raven_rt::fs::mount("/ufs", "ufs:") {
        println!("vf01: fail UFS mount {error:?}");
        return 1;
    }
    if !make_dir(DIRECTORY) {
        return 1;
    }
    for (name, bytes) in [(MAIN_PATH, MAIN), (DSO_PATH, DSO)] {
        if !write_file(name, bytes) {
            return 1;
        }
    }
    exercise()
}

#[cfg(not(feature = "ufs"))]
fn exercise() -> i32 {
    let options = SpawnOptions {
        args: &[MAIN_PATH],
        env: &["LD_DEBUG=files"],
    };
    let mut sys = RtSys;
    let status =
        match spawn_file_image_with_fdmap_cwd(MAIN_PATH, &options, b"/", &[], false, &mut sys) {
            Ok(handle) => {
                let status = wait_process(handle.0).unwrap_or(-1);
                let _ = close_handle(handle.0);
                status
            }
            Err(_) => -1,
        };
    println!("vf01: child exit={status}");
    if status != 0 {
        println!("vf01: fail exit={status}");
        return 1;
    }
    println!("vf01: runner ok");
    0
}

#[cfg(feature = "ufs")]
mod ufs;
#[cfg(feature = "ufs")]
fn exercise() -> i32 {
    match ufs::exercise() {
        Ok(()) => 0,
        Err(error) => {
            println!("vf01: fail UFS fixture {error:?}");
            1
        }
    }
}
