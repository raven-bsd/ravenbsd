// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S884 on-target ABI probe. `S884_GENERATED` is produced by
//! `raven-toolchain-abi` from the shipped C headers and holds one assertion per
//! C-facing constant and record layout; the probe fails on the first mismatch.

include!(env!("S884_GENERATED"));

fn main() {
    println!("s884-libc-abi: start");
    check();
    println!("s884-libc-abi: ok");
}
