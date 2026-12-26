// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! R01 `windows/read` acceptance fixture.
//!
//! Starts `initfsd` from the fixture image and reads a 6 MiB file through the `initfs:` scheme.
//! Every 4 KiB page has a distinct first byte, `0xA5` in the body and `0x5A` last, so the
//! fixture can prove the exact returned bytes. The kernel's `initfs-map` lines report the
//! leaves and batches for each window; the qtest asserts the exact counts:
//! aligned 4 KiB -> 1 leaf, unaligned 4 KiB -> 2, final byte -> 1, zero/EOF -> no mapping.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_scheme::Client;

entry!(main);

const PAGE: usize = 4096;
const FILE_PAGES: usize = 1536;
const FILE_LEN: usize = FILE_PAGES * PAGE;
const PATH: &str = "initfs:/big.bin";
/// S11 wire read bit (`Client::open` takes wire flags, not Linux `O_RDONLY`).
const READ_ONLY: u32 = 1;

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("windows: ok");
            0
        }
        Err(message) => {
            println!("windows: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map".to_string())?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse".to_string())?;
    spawn(
        &initfs,
        "/usr/libexec/initfsd",
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|error| format!("spawn initfsd: {error:?}"))?;
    wait_scheme()?;

    let client = Client::new();
    let file = open(&client)?;
    let mut buffer = [0u8; PAGE];

    // Aligned 4 KiB: exactly one leaf.
    println!("windows: aligned-read");
    let length = client
        .pread(file, 0, &mut buffer)
        .map_err(|error| format!("aligned pread: {}", error.description()))?;
    if length != PAGE {
        return Err(format!("aligned length {length}"));
    }
    check_page(&buffer, 0)?;
    println!("windows: aligned ok");

    // Unaligned 4 KiB: page0[1..] + page1[0], exactly two leaves.
    println!("windows: unaligned-read");
    let length = client
        .pread(file, 1, &mut buffer)
        .map_err(|error| format!("unaligned pread: {}", error.description()))?;
    if length != PAGE {
        return Err(format!("unaligned length {length}"));
    }
    if buffer[0] != 0xA5 {
        return Err(format!("unaligned head {:02x}", buffer[0]));
    }
    if buffer[PAGE - 2] != 0x5A {
        return Err(format!("unaligned page0 tail {:02x}", buffer[PAGE - 2]));
    }
    if buffer[PAGE - 1] != first_byte(1) {
        return Err(format!("unaligned page1 head {:02x}", buffer[PAGE - 1]));
    }
    println!("windows: unaligned ok");

    // Final byte: one leaf, short count.
    println!("windows: tail-read");
    let length = client
        .pread(file, (FILE_LEN - 1) as u64, &mut buffer)
        .map_err(|error| format!("tail pread: {}", error.description()))?;
    if length != 1 || buffer[0] != 0x5A {
        return Err(format!("tail length {length} byte {:02x}", buffer[0]));
    }
    println!("windows: tail ok");

    // Zero request and EOF: no window is mapped.
    println!("windows: zero-eof-read");
    let zero = client
        .pread(file, 0, &mut [])
        .map_err(|error| format!("zero pread: {}", error.description()))?;
    if zero != 0 {
        return Err(format!("zero length {zero}"));
    }
    let eof = client
        .pread(file, FILE_LEN as u64, &mut buffer)
        .map_err(|error| format!("eof pread: {}", error.description()))?;
    if eof != 0 {
        return Err(format!("eof length {eof}"));
    }
    println!("windows: zero-eof ok");

    // Two ordinary OFDs and interleaved positional/sequential reads: no cursor drift.
    println!("windows: two-ofd-read");
    let second = open(&client)?;
    let length = client
        .pread(file, (2 * PAGE) as u64, &mut buffer)
        .map_err(|error| format!("interleaved pread: {}", error.description()))?;
    if length != PAGE || buffer[0] != first_byte(2) {
        return Err("interleaved pread page 2".to_string());
    }
    let length = client
        .read(file, 0, &mut buffer)
        .map_err(|error| format!("interleaved read a0: {}", error.description()))?;
    if length != PAGE || buffer[0] != first_byte(0) {
        return Err("cursor moved by pread".to_string());
    }
    let length = client
        .read(second, 0, &mut buffer)
        .map_err(|error| format!("interleaved read b0: {}", error.description()))?;
    if length != PAGE || buffer[0] != first_byte(0) {
        return Err("second OFD page 0".to_string());
    }
    let length = client
        .read(file, 0, &mut buffer)
        .map_err(|error| format!("interleaved read a1: {}", error.description()))?;
    if length != PAGE || buffer[0] != first_byte(1) {
        return Err("first OFD cursor drift".to_string());
    }
    println!("windows: two-ofd ok");

    let _ = client.close(second);
    let _ = client.close(file);
    Ok(())
}

fn open(client: &Client) -> Result<Handle, String> {
    client
        .open(PATH, READ_ONLY)
        .map_err(|error| format!("open {PATH}: {}", error.description()))
}

fn wait_scheme() -> Result<(), String> {
    let client = Client::new();
    let mut last = None;
    for _ in 0..3000 {
        match client.open("initfs:", READ_ONLY) {
            Ok(handle) => {
                let _ = client.close(handle);
                return Ok(());
            }
            Err(error) => last = Some(error),
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!(
        "initfs scheme timeout last={:?}",
        last.map(|error| error.0)
    ))
}

fn first_byte(page: usize) -> u8 {
    ((page % 251) + 1) as u8
}

fn check_page(buffer: &[u8], page: usize) -> Result<(), String> {
    if buffer[0] != first_byte(page) {
        return Err(format!("page {page} head {:02x}", buffer[0]));
    }
    if buffer[PAGE - 1] != 0x5A {
        return Err(format!("page {page} tail {:02x}", buffer[PAGE - 1]));
    }
    if buffer[1..PAGE - 1].iter().any(|byte| *byte != 0xA5) {
        return Err(format!("page {page} body"));
    }
    Ok(())
}
