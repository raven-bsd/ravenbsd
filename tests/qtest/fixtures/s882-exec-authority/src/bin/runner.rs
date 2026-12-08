// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S882 executable-image runner.
//!
//! A tiny static image whose only observable behaviour is `exit(7)`. The authority fixture maps
//! it from the file bytes and, after the credential transition, rewrites the file through a
//! writable alias; the process must still exit 7 because the sealed executable page is a
//! kernel-owned copy, not the aliased object.

#![no_std]
#![no_main]

use raven_rt::entry;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    7
}
