// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K141: four actual large reads through each real file provider, with fixed bytes.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use raven_abi::types::clock;
use raven_initfs::Initfs;
use raven_proto_fs::{O_CREAT, O_RDWR, OpenFlags};
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_scheme::Client;

raven_rt::entry!(main);

const SIZE: usize = 3_019_776;
const WINDOW: usize = SIZE;
const RUNS: usize = 4;

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => 0,
        Err(error) => {
            raven_rt::println!("large-read: FAIL {error}");
            1
        }
    }
}

fn now_ms() -> Result<i64, String> {
    let time =
        raven_rt::clock_get(clock::MONOTONIC).map_err(|error| format!("clock: {error:?}"))?;
    Ok(time.tv_sec * 1000 + time.tv_nsec / 1_000_000)
}

fn run() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map".to_string())?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse".to_string())?;
    let client = Client::new();
    for (path, scheme) in [
        ("/sbin/initfsd", "initfs:"),
        ("/sbin/ramfsd", "ramfs:"),
        ("/sbin/vfsd", "file:"),
    ] {
        raven_rt::println!("large-read: spawning {scheme}");
        spawn(
            &initfs,
            path,
            &SpawnOptions {
                args: &[],
                env: &[],
            },
        )
        .map_err(|error| format!("spawn {path}: {error:?}"))?;
        let start = now_ms()?;
        loop {
            if let Ok(handle) = client.open_flags(scheme, OpenFlags::READ) {
                client
                    .close(handle)
                    .map_err(|error| format!("close: {error:?}"))?;
                raven_rt::println!("large-read: ready {scheme}");
                break;
            }
            if now_ms()? - start >= 30000 {
                return Err(format!("service {scheme} not ready"));
            }
            raven_rt::yield_now();
        }
    }
    let mut buffer = vec![0x5a; WINDOW];
    let create = OpenFlags::from_linux(O_RDWR | O_CREAT)
        .map_err(|error| format!("create flags: {error:?}"))?;
    let file = client
        .open_flags("file:/tmp/large-read", create)
        .map_err(|error| format!("create: {error:?}"))?;
    let mut done = 0;
    while done < SIZE {
        let want = (SIZE - done).min(WINDOW);
        let written = client
            .write(file, 0, &buffer[..want])
            .map_err(|error| format!("prepare: {error:?}"))?;
        if written != want {
            return Err("short preparation write".to_string());
        }
        done += written;
    }
    client
        .close(file)
        .map_err(|error| format!("close: {error:?}"))?;
    for (provider, path) in [
        ("initfs", "file:/large-read"),
        ("ramfs", "file:/tmp/large-read"),
    ] {
        raven_rt::println!("large-read: {provider} start");
        let start = now_ms()?;
        for _ in 0..RUNS {
            let file = client
                .open_flags(path, OpenFlags::READ)
                .map_err(|error| format!("open {path}: {error:?}"))?;
            let mut done = 0;
            while done < SIZE {
                let want = (SIZE - done).min(WINDOW);
                buffer[..want].fill(0);
                let read = client
                    .read(file, 0, &mut buffer[..want])
                    .map_err(|error| format!("read {path}: {error:?}"))?;
                if read != want || buffer[..read].iter().any(|byte| *byte != 0x5a) {
                    return Err(format!(
                        "wrong bytes/count from {path} at {done}: {read}/{want}"
                    ));
                }
                done += read;
            }
            if client
                .read(file, 0, &mut buffer[..1])
                .map_err(|error| format!("EOF {path}: {error:?}"))?
                != 0
            {
                return Err(format!("missing EOF from {path}"));
            }
            client
                .close(file)
                .map_err(|error| format!("close: {error:?}"))?;
        }
        let elapsed = now_ms()? - start;
        if elapsed >= 4000 {
            return Err(format!(
                "{provider} four reads took {elapsed} ms, limit <4000"
            ));
        }
        raven_rt::println!("large-read: {provider} bytes={SIZE} runs={RUNS} ms={elapsed} ok");
    }
    raven_rt::println!("large-read: ok");
    Ok(())
}
