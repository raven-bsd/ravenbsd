// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `failsync:` provider: every `SYNC` reports in-band `EIO`.

#![no_std]
#![no_main]

use raven_rt::entry;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    raven_io_sync::serve("failsync", true)
}
