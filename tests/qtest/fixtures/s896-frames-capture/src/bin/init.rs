// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S896 controller: one-page, multi-page, partial-failure and concurrent captures.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_s896_frames_capture::{
    O_RDWR, PAGE, all_equal, close, fill, map_anonymous, map_initfs_image, nanosleep, open, read,
    read_raw, unmap,
};

entry!(main);

const SERVER: &str = "/server";
const CLIENT: &str = "/client";
const CLIENT_COUNT: usize = 4;
const RETRIES: usize = 2000;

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
            println!("s896: spawn {} failed: {:?}", path, error);
            Err(Errno::EIO)
        }
    }
}

fn wait_ok(child: Handle) -> bool {
    matches!(raven_s896_frames_capture::proc_wait(child), Ok(0))
}

fn read_pages(handle: Handle, pages: usize) -> bool {
    let len = pages * PAGE;
    let buffer = match map_anonymous(len) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    // SAFETY: `buffer` is a writable private mapping of `pages` pages.
    unsafe { fill(buffer as usize, len, 0) };
    // SAFETY: `buffer` is the live private mapping.
    let slice = unsafe { core::slice::from_raw_parts_mut(buffer, len) };
    let ok = read(handle, slice) == Ok(len)
        // SAFETY: `buffer` is still the live private mapping.
        && unsafe { all_equal(buffer as usize, len, 0x5a) };
    let _ = unmap(buffer as usize, len);
    ok
}

fn partial_failure(handle: Handle) -> bool {
    const PAGES: usize = 5;
    let len = PAGES * PAGE;
    let buffer = match map_anonymous(len) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    if unmap(buffer as usize + 2 * PAGE, PAGE).is_err() {
        let _ = unmap(buffer as usize, len);
        return false;
    }
    // The kernel allocates the capture frames before it validates the client range, so this
    // request reaches the middle-page hole with five frames already owned.
    let failed = read_raw(handle, buffer as usize, len) == Err(Errno::EFAULT);
    let _ = unmap(buffer as usize, 2 * PAGE);
    let _ = unmap(buffer as usize + 3 * PAGE, 2 * PAGE);
    // The server must still answer after the failed capture released its frames.
    failed && read_pages(handle, 1)
}

fn main(_args: raven_rt::Args) -> i32 {
    let image = match map_initfs_image() {
        Ok(image) => image,
        Err(_) => {
            println!("s896: initfs map failed");
            return 1;
        }
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("s896: initfs parse failed");
            return 1;
        }
    };
    let _server = match spawn_child(&initfs, SERVER) {
        Ok(handle) => handle,
        Err(_) => {
            println!("s896: server spawn failed");
            return 1;
        }
    };
    let control = match open_retry("s896:buf") {
        Ok(handle) => handle,
        Err(_) => {
            println!("s896: server did not register");
            return 1;
        }
    };

    if !read_pages(control, 1) {
        println!("s896: one-page capture failed");
        return 1;
    }
    println!("s896: capture_batch_alloc one-page ok");

    if !read_pages(control, 3) {
        println!("s896: three-page capture failed");
        return 1;
    }
    println!("s896: capture_batch_alloc three-page ok");

    if !read_pages(control, 128) {
        println!("s896: 128-page capture failed");
        return 1;
    }
    println!("s896: capture_batch_alloc 128-page ok");

    if !partial_failure(control) {
        println!("s896: partial capture did not release");
        return 1;
    }
    println!("s896: capture_partial_failure ok");

    let mut clients = [Handle::NONE; CLIENT_COUNT];
    for slot in &mut clients {
        match spawn_child(&initfs, CLIENT) {
            Ok(handle) => *slot = handle,
            Err(_) => {
                println!("s896: client spawn failed");
                return 1;
            }
        }
    }
    for client in clients {
        if !wait_ok(client) {
            println!("s896: concurrent client failed");
            return 1;
        }
    }
    println!("s896: capture_concurrent ok");

    let _ = close(control);
    println!("s896: matrix ok");
    0
}
