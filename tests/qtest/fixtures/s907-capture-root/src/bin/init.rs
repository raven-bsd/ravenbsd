// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S907 controller: one-byte output, input and CALL requests with an unrelated peer online.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_s907_capture_root::{
    O_RDWR, PAGE, all_equal, call, close, fill, map_anonymous, map_initfs_image, nanosleep, open,
    read, unmap, write,
};

entry!(main);

const SERVER: &str = "/server";
const PEER: &str = "/peer";
const RETRIES: usize = 2000;
const ONE: usize = 1;

fn open_retry(path: &str) -> Result<Handle, Errno> {
    let mut attempt = 0usize;
    while attempt < RETRIES {
        match open(path, O_RDWR) {
            Ok(handle) => return Ok(handle),
            Err(Errno::ENOENT) => {
                let _ = nanosleep(1_000_000);
                attempt = attempt.saturating_add(1);
            }
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

fn spawn_child(initfs: &Initfs<'_>, path: &str) -> Result<Handle, Errno> {
    match spawn(
        initfs,
        path,
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    ) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            println!("s907: spawn {} failed: {:?}", path, error);
            Err(Errno::EIO)
        }
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    let image = match map_initfs_image() {
        Ok(image) => image,
        Err(_) => {
            println!("s907: initfs map failed");
            return 1;
        }
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("s907: initfs parse failed");
            return 1;
        }
    };
    let _server = match spawn_child(&initfs, SERVER) {
        Ok(handle) => handle,
        Err(_) => {
            println!("s907: server spawn failed");
            return 1;
        }
    };
    let control = match open_retry("s907:buf") {
        Ok(handle) => handle,
        Err(_) => {
            println!("s907: server did not register");
            return 1;
        }
    };

    let buffer = match map_anonymous(PAGE) {
        Ok(buffer) => buffer,
        Err(_) => {
            println!("s907: buffer map failed");
            return 1;
        }
    };
    // SAFETY: `buffer` is a writable private mapping of one page.
    unsafe { fill(buffer as usize, PAGE, 0) };
    // SAFETY: `buffer` is the live private mapping.
    let one = unsafe { core::slice::from_raw_parts_mut(buffer, ONE) };

    // Warm the one-time page-table and kernel-cache allocations before the measured RPCs, and
    // start the unrelated peer only after that warm-up.
    if read(control, one) != Ok(ONE) {
        println!("s907: warm-up read failed");
        return 1;
    }
    let _peer = match spawn_child(&initfs, PEER) {
        Ok(handle) => handle,
        Err(_) => {
            println!("s907: peer spawn failed");
            return 1;
        }
    };

    // SAFETY: `buffer` is a writable private mapping of one page.
    unsafe { fill(buffer as usize, PAGE, 0) };
    if read(control, one) != Ok(ONE) {
        println!("s907: read failed");
        return 1;
    }
    // SAFETY: `buffer` is still the live private mapping.
    if !unsafe { all_equal(buffer as usize, ONE, 0x5a) } {
        println!("s907: read data mismatch");
        return 1;
    }
    println!("s907: read ok");

    // SAFETY: `buffer` is a writable private mapping of one page.
    unsafe { fill(buffer as usize, PAGE, 0x3c) };
    if write(control, one) != Ok(ONE) {
        println!("s907: write failed");
        return 1;
    }
    println!("s907: write ok");

    let mut response = [0u8; ONE];
    // SAFETY: `buffer` is a writable private mapping of one page.
    unsafe { fill(buffer as usize, PAGE, 0x3c) };
    if call(control, one, Some(&mut response)) != Ok(ONE) {
        println!("s907: call failed");
        return 1;
    }
    if response != [0x5a] {
        println!("s907: call data mismatch");
        return 1;
    }
    println!("s907: call ok");

    let _ = unmap(buffer as usize, PAGE);
    let _ = close(control);
    println!("s907: matrix ok");
    0
}
