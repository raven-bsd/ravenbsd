// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S882 startup-hardening fixture.
//!
//! `/init` starts the initfs file server, then starts `/child` twenty times through
//! `raven-spawn` (the userspace spawner). The dynamic PIE child reports its PIE base, the
//! interpreter base, its initial stack and the first `AT_RANDOM` word on an inherited pipe.
//! The fixture checks the placement windows, page alignment, the non-zero guard seed and the
//! spread across runs.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::pipe;
use raven_rt::println;
use raven_rt::spawn::{RtSys, SpawnFd, SpawnOptions, close_handle, spawn_with_fdmap, wait_process};
use raven_rt::sys;

entry!(main);

const RUNS: usize = 20;
const PAGE: u64 = 4096;
const STACK_SIZE: u64 = 256 * 1024;
const STACK_WINDOW: u64 = 8 * 1024 * 1024;
const PIE_BASE: u64 = 0x0000_1000_0000_0000;
const PIE_WINDOW: u64 = 0x4000_0000;
const INTERP_BASE: u64 = 0x0000_2000_0000_0000;
const INTERP_WINDOW: u64 = 0x4000_0000;
const CHILD: &str = "/child";
const REPORT_FD: i32 = 3;
const REPORT_LEN: usize = 4 * core::mem::size_of::<u64>();

#[cfg(target_arch = "x86_64")]
const USER_END: u64 = raven_abi::layout::x86_64::USER_END;
#[cfg(target_arch = "aarch64")]
const USER_END: u64 = raven_abi::layout::aarch64::USER_END;

/// The four values the child reports.
#[derive(Clone, Copy, Default)]
struct Layout {
    stack: u64,
    pie: u64,
    interp: u64,
    random: u64,
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("s882: pass runs={RUNS}");
            0
        }
        Err(error) => {
            println!("s882: FAIL {error}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| String::from("initfs map"))?;
    let initfs = Initfs::parse(image).map_err(|_| String::from("initfs parse"))?;

    let mut runs = Vec::with_capacity(RUNS);
    for run in 0..RUNS {
        runs.push(one_run(&initfs, run)?);
    }

    let mut ok = true;
    for (run, layout) in runs.iter().enumerate() {
        println!(
            "s882: run={run} pie={:#x} interp={:#x} stack={:#x} random={:#x}",
            layout.pie, layout.interp, layout.stack, layout.random
        );
        if !page_aligned(layout.pie) || !in_window(layout.pie, PIE_BASE, PIE_WINDOW) {
            println!("s882: FAIL run={run} pie={:#x}", layout.pie);
            ok = false;
        }
        if !page_aligned(layout.interp) || !in_window(layout.interp, INTERP_BASE, INTERP_WINDOW) {
            println!("s882: FAIL run={run} interp={:#x}", layout.interp);
            ok = false;
        }
        if layout.stack < USER_END - STACK_SIZE - STACK_WINDOW + PAGE || layout.stack >= USER_END {
            println!("s882: FAIL run={run} stack={:#x}", layout.stack);
            ok = false;
        }
        if layout.random == 0 {
            println!("s882: FAIL run={run} zero AT_RANDOM");
            ok = false;
        }
    }

    let stack_count = distinct(runs.iter().map(|layout| layout.stack));
    let pie_count = distinct(runs.iter().map(|layout| layout.pie));
    let interp_count = distinct(runs.iter().map(|layout| layout.interp));
    println!(
        "s882: summary distinct-stack={stack_count} distinct-pie={pie_count} distinct-interp={interp_count}"
    );
    if !ok {
        return Err(String::from("placement check"));
    }
    if stack_count < 2 || pie_count < 2 || interp_count < 2 {
        return Err(String::from("partial-spread"));
    }
    Ok(())
}

fn one_run(initfs: &Initfs<'_>, run: usize) -> Result<Layout, String> {
    let (read, write) = pipe::pipe().map_err(|error| format!("run={run} pipe {error:?}"))?;
    let fdmap = [SpawnFd {
        fd: REPORT_FD,
        handle: write.0,
        kind: 4,
        status: 1,
        event: 0,
    }];
    let options = SpawnOptions {
        args: &[CHILD, "child"],
        env: &[],
    };
    let mut sys = RtSys;
    let child = spawn_with_fdmap(initfs, CHILD, &options, b"/", &fdmap, &mut sys)
        .map_err(|error| format!("run={run} spawn {error:?}"))?;
    let _ = close_handle(write.0);
    let layout = read_layout(read).map_err(|error| format!("run={run} read {error:?}"))?;
    let _ = close_handle(read.0);
    let code = wait_process(child.0).map_err(|error| format!("run={run} wait {error:?}"))?;
    if code != 0 {
        return Err(format!("run={run} child exit={code}"));
    }
    Ok(layout)
}

fn read_layout(handle: Handle) -> Result<Layout, Errno> {
    let mut buffer = [0u8; REPORT_LEN];
    let mut got = 0usize;
    while got < buffer.len() {
        match sys::read(handle, &mut buffer[got..]) {
            Ok(0) => return Err(Errno::EIO),
            Ok(count) => got = got.saturating_add(count),
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(error),
        }
    }
    let word = |offset: usize| -> u64 {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&buffer[offset..offset + 8]);
        u64::from_le_bytes(bytes)
    };
    Ok(Layout {
        stack: word(0),
        pie: word(8),
        interp: word(16),
        random: word(24),
    })
}

fn page_aligned(value: u64) -> bool {
    value != 0 && value.is_multiple_of(PAGE)
}

fn in_window(value: u64, base: u64, window: u64) -> bool {
    value >= base && value - base < window
}

fn distinct(values: impl Iterator<Item = u64>) -> usize {
    let mut unique = Vec::new();
    for value in values {
        if !unique.contains(&value) {
            unique.push(value);
        }
    }
    unique.len()
}
