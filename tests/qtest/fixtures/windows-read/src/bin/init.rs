// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VF02 `windows/read` fixture.
//!
//! The initfs image carries a 6 MiB `/big.bin` whose pages are distinct (page `p` starts with
//! `(p % 251) + 1`, the body is `0xA5` and the final byte is `0x5A`). The fixture spawns the
//! production `initfsd`, opens the entry twice and reads through `initfs:`. Each read prints a
//! marker before it issues the request, so the kernel's `initfs-map` line for that operation is
//! anchored to the read the case asserts.

#![no_std]
#![no_main]

use raven_abi::PAGE_SIZE;
use raven_abi::errno::Errno;
use raven_abi::types::{Handle, prot};
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys;
use raven_scheme::Client;

entry!(main);

const READ: u32 = 1;
const BIG_PATH: &str = "initfs:/big.bin";
const BIG_LEN: u64 = 6 * 1024 * 1024;
const READY_RETRIES: u32 = 4000;
const PAGE_BODY: u8 = 0xA5;
const LAST_BYTE: u8 = 0x5A;

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("windows: ok");
            0
        }
        Err(step) => {
            println!("windows: fail {step}");
            1
        }
    }
}

fn run() -> Result<(), &'static str> {
    let image = sys::map_initfs().map_err(|_| "initfs map")?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    let _server = spawn(
        &initfs,
        "/sbin/initfsd",
        &SpawnOptions {
            args: &["/sbin/initfsd"],
            env: &[],
        },
    )
    .map_err(|_| "initfsd spawn")?;
    let client = Client::new();
    let file = open_ready(&client)?;

    aligned(&client, file)?;
    unaligned(&client, file)?;
    tail(&client, file)?;
    zero_and_eof(&client, file)?;
    two_ofds(&client, file)?;
    failures(image.len())?;

    let _ = client.close(file);
    Ok(())
}

/// Open `/big.bin` once `initfsd` has registered the scheme.
fn open_ready(client: &Client) -> Result<Handle, &'static str> {
    let mut attempt = 0;
    loop {
        match client.open(BIG_PATH, READ) {
            Ok(file) => return Ok(file),
            Err(Errno::ENOENT | Errno::EACCES) if attempt < READY_RETRIES => {
                attempt += 1;
                sys::nanosleep(1_000_000).map_err(|_| "ready sleep")?;
            }
            Err(_) => return Err("big open"),
        }
    }
}

/// A page-aligned 4 KiB read maps exactly one leaf.
fn aligned(client: &Client, file: Handle) -> Result<(), &'static str> {
    println!("windows: aligned-read");
    let mut buffer = [0u8; PAGE_SIZE];
    let read = client
        .pread(file, 0, &mut buffer)
        .map_err(|_| "aligned read")?;
    if read != PAGE_SIZE {
        return Err("aligned length");
    }
    if buffer[0] != 1 || buffer[1..].iter().any(|byte| *byte != PAGE_BODY) {
        return Err("aligned bytes");
    }
    println!("windows: aligned ok");
    Ok(())
}

/// An unaligned 4 KiB read spans two leaves and keeps the displacement.
fn unaligned(client: &Client, file: Handle) -> Result<(), &'static str> {
    println!("windows: unaligned-read");
    let mut buffer = [0u8; PAGE_SIZE];
    let read = client
        .pread(file, 1, &mut buffer)
        .map_err(|_| "unaligned read")?;
    if read != PAGE_SIZE {
        return Err("unaligned length");
    }
    if buffer[..PAGE_SIZE - 1]
        .iter()
        .any(|byte| *byte != PAGE_BODY)
    {
        return Err("unaligned page tail");
    }
    if buffer[PAGE_SIZE - 1] != 2 {
        return Err("unaligned next page head");
    }
    println!("windows: unaligned ok");
    Ok(())
}

/// The final byte of the entry maps one leaf.
fn tail(client: &Client, file: Handle) -> Result<(), &'static str> {
    println!("windows: tail-read");
    let mut buffer = [0u8; 1];
    let read = client
        .pread(file, BIG_LEN - 1, &mut buffer)
        .map_err(|_| "tail read")?;
    if read != 1 || buffer[0] != LAST_BYTE {
        return Err("tail byte");
    }
    println!("windows: tail ok");
    Ok(())
}

/// A zero-length request and a read at EOF map nothing.
fn zero_and_eof(client: &Client, file: Handle) -> Result<(), &'static str> {
    println!("windows: zero-eof-read");
    let mut empty = [0u8; 0];
    let read = client.read(file, 0, &mut empty).map_err(|_| "zero read")?;
    if read != 0 {
        return Err("zero length");
    }
    let mut buffer = [0u8; 1];
    let read = client
        .pread(file, BIG_LEN, &mut buffer)
        .map_err(|_| "eof read")?;
    if read != 0 {
        return Err("eof length");
    }
    println!("windows: zero-eof ok");
    Ok(())
}

/// Two ordinary OFDs keep independent cursors while positional reads stay positional.
fn two_ofds(client: &Client, file: Handle) -> Result<(), &'static str> {
    println!("windows: two-ofd-read");
    let second = client.open(BIG_PATH, READ).map_err(|_| "second open")?;
    let mut buffer = [0u8; PAGE_SIZE];

    let read = client
        .pread(file, 2 * PAGE_SIZE as u64, &mut buffer)
        .map_err(|_| "two-ofd pread")?;
    if read != PAGE_SIZE || buffer[0] != 3 {
        return Err("two-ofd pread bytes");
    }

    let read = client
        .read(file, 0, &mut buffer)
        .map_err(|_| "first read")?;
    if read != PAGE_SIZE || buffer[0] != 1 {
        return Err("first ofd page");
    }

    let read = client
        .read(second, 0, &mut buffer)
        .map_err(|_| "second read")?;
    if read != PAGE_SIZE || buffer[0] != 1 {
        return Err("second ofd page");
    }

    let read = client
        .read(file, 0, &mut buffer)
        .map_err(|_| "first next read")?;
    if read != PAGE_SIZE || buffer[0] != 2 {
        return Err("first ofd next page");
    }

    let _ = client.close(second);
    println!("windows: two-ofd ok");
    Ok(())
}

/// Map and unmap errors are terminal, leave no mapping and do not poison later reads.
fn failures(image_len: usize) -> Result<(), &'static str> {
    println!("windows: map-failure");
    match sys::with_initfs_subrange(image_len, PAGE_SIZE, prot::READ, |_| ()) {
        Err(Errno::EINVAL) => {}
        Err(_) => return Err("map failure errno"),
        Ok(()) => return Err("map failure accepted"),
    }
    let length = sys::with_initfs_subrange(0, PAGE_SIZE, prot::READ, |bytes| bytes.len())
        .map_err(|_| "valid window after map failure")?;
    if length != PAGE_SIZE {
        return Err("map failure leaked");
    }
    println!("windows: map-failure ok");

    println!("windows: unmap-failure");
    let address = sys::map_initfs_subrange(0, PAGE_SIZE, prot::READ).map_err(|_| "unmap map")?;
    sys::unmap(Handle::SELF_PROC, address, PAGE_SIZE).map_err(|_| "unmap clean")?;
    match sys::unmap(Handle::SELF_PROC, address, PAGE_SIZE) {
        Err(Errno::EINVAL) => {}
        Err(_) => return Err("unmap failure errno"),
        Ok(()) => return Err("unmap failure accepted"),
    }
    let again = sys::map_initfs_subrange(0, PAGE_SIZE, prot::READ).map_err(|_| "unmap remap")?;
    sys::unmap(Handle::SELF_PROC, again, PAGE_SIZE).map_err(|_| "unmap remap clean")?;
    println!("windows: unmap-failure ok");
    Ok(())
}
