// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S882 PT_INTERP main image.
//!
//! The authority fixture only needs a well-formed `ET_DYN` main that names the static runner as
//! its interpreter; the kernel starts at the interpreter entry, so this image is authenticated
//! and mapped but never executed.

#![no_std]
#![no_main]

use raven_rt::entry;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    0
}
