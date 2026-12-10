// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S891 probe: exits immediately so the kernel's own teardown evidence prints the live
//! pager-object count after each controller scenario.

#![no_std]
#![no_main]

use raven_rt::entry;

extern crate raven_s891_pager;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    0
}
