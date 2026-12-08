// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S896 concurrent client: one three-page capture read, then exit.

#![no_std]
#![no_main]

use raven_rt::entry;
use raven_rt::println;
use raven_s896_frames_capture::{
    O_RDWR, PAGE, all_equal, close, fill, map_anonymous, open, read, unmap,
};

entry!(main);

const PAGES: usize = 3;

fn main(_args: raven_rt::Args) -> i32 {
    let buffer = match map_anonymous(PAGES * PAGE) {
        Ok(buffer) => buffer,
        Err(_) => {
            println!("s896: client map failed");
            return 1;
        }
    };
    // SAFETY: `buffer` is a writable private mapping of `PAGES` pages.
    unsafe { fill(buffer as usize, PAGES * PAGE, 0) };
    let handle = match open("s896:buf", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => {
            let _ = unmap(buffer as usize, PAGES * PAGE);
            println!("s896: client open failed");
            return 1;
        }
    };
    // SAFETY: `buffer` is the live private mapping.
    let slice = unsafe { core::slice::from_raw_parts_mut(buffer, PAGES * PAGE) };
    if read(handle, slice) != Ok(PAGES * PAGE) {
        let _ = close(handle);
        let _ = unmap(buffer as usize, PAGES * PAGE);
        println!("s896: client read failed");
        return 1;
    }
    // SAFETY: `buffer` is still the live private mapping.
    let ok = unsafe { all_equal(buffer as usize, PAGES * PAGE, 0x5a) };
    let _ = close(handle);
    let _ = unmap(buffer as usize, PAGES * PAGE);
    if !ok {
        println!("s896: client data mismatch");
        return 1;
    }
    println!("s896: client ok");
    0
}
