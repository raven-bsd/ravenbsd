// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `/init` for the S881 flock open-file-description qtest.

#![no_std]
#![no_main]

use raven_rt::entry;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    raven_flock_ofd::init_main()
}
