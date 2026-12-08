// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `/init` for the S882 privileged-execution authority qtest.

#![no_std]
#![no_main]

use raven_rt::entry;

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    raven_s882_exec_authority::init(args)
}
