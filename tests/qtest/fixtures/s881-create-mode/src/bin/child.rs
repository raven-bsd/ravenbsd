// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `/child` for the S881 creation-mode qtest: report a second process's view of the mode.

#![no_std]
#![no_main]

use raven_rt::entry;

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    raven_s881_create_mode::child_main(&args)
}
