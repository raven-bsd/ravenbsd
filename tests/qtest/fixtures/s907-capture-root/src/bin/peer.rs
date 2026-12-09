// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S907 unrelated peer: stays online with its own address space while the controller runs.

#![no_std]
#![no_main]

use raven_rt::entry;
use raven_rt::println;
use raven_s907_capture_root::nanosleep;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    println!("s907: peer online");
    let mut round = 0usize;
    while round < 400 {
        let _ = nanosleep(5_000_000);
        round = round.saturating_add(1);
    }
    println!("s907: peer done");
    0
}
