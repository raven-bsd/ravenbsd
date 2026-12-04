// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S788 exec target: the new image a client execs into during an in-flight capture. It maps
//! its own page and proves the old capture's copy-back did not reach it.

#![no_std]
#![no_main]

use raven_capture_integrity::{PAGE, all_equal, fill, map_anonymous, nanosleep};
use raven_rt::entry;
use raven_rt::println;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    let buffer = match map_anonymous(PAGE) {
        Ok(buffer) => buffer,
        Err(_) => {
            println!("ci: exec map failed");
            return 1;
        }
    };
    // SAFETY: `buffer` is a fresh private page.
    unsafe { fill(buffer as usize, PAGE, 0xaa) };
    // Give the old request time to finish its copy-back against the replaced address space.
    let _ = nanosleep(300_000_000);
    // SAFETY: `buffer` is still the private mapping.
    if unsafe { all_equal(buffer as usize, PAGE, 0xaa) } {
        println!("ci: exec ok");
        0
    } else {
        println!("ci: exec page corrupted");
        1
    }
}
