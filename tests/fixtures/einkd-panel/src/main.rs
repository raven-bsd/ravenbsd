// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `/init` and host entry point for the fake-panel UC8179 fixture.
//!
//! It prints the asserted command/data transcript and the measured digests, then exits 0. A
//! mismatch prints a `FAIL` line and exits 1, so the qtest case fails on the transcript.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
use raven_rt::println;
#[cfg(not(target_os = "none"))]
use std::println;

use einkd_panel_fixture::{INIT_SEQUENCE, run_checks};
use ravenbsd_eink::{CMD_DEEP_SLEEP, CMD_POWER_OFF};

#[cfg(target_os = "none")]
mod program {
    use raven_rt::entry;

    entry!(main);

    fn main(_args: raven_rt::Args) -> i32 {
        super::run()
    }
}

#[cfg(not(target_os = "none"))]
fn main() {
    std::process::exit(run());
}

struct Hex<'a>(&'a [u8]);

impl core::fmt::Display for Hex<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

fn run() -> i32 {
    match run_checks() {
        Ok(report) => {
            for (command, data) in INIT_SEQUENCE {
                if data.is_empty() {
                    println!("einkd-panel: init {command:02x}");
                } else {
                    println!("einkd-panel: init {command:02x} {}", Hex(data));
                }
            }
            println!(
                "einkd-panel: init bytes={} fnv={:016x} commands={}",
                report.init_bytes, report.init_fnv, report.init_commands
            );
            println!(
                "einkd-panel: frame len={} fnv={:016x} first=7f last=ff",
                report.frame_bytes, report.frame_fnv
            );
            println!(
                "einkd-panel: sleep power_off={CMD_POWER_OFF:02x} deep_sleep={CMD_DEEP_SLEEP:02x} wake=a5"
            );
            println!(
                "einkd-panel: busy_timeout polls={} delays={}",
                report.busy_polls, report.busy_delays
            );
            println!("einkd-panel: PASS");
            0
        }
        Err(failure) => {
            println!("einkd-panel: FAIL {failure:?}");
            1
        }
    }
}
