// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S33 exec client for queued interruption, delivered interruption and provider exit.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_rt::entry;
use raven_rt::println;
use raven_s33_ipc::{O_READ, exec_probe, open};

entry!(main);

extern "C" fn interrupted(_signo: i32) {}

fn main(args: raven_rt::Args) -> i32 {
    let queued = args.iter().any(|arg| arg == "queued");
    let delivered = args.iter().any(|arg| arg == "delivered");
    let (path, expected, marker) = if queued {
        (
            "s33:exec-queued",
            Errno::EINTR,
            "queued internal exec interrupted",
        )
    } else if delivered {
        (
            "s33:exec-interrupt",
            Errno::EINTR,
            "delivered internal exec interrupted",
        )
    } else {
        ("s33:exec-death", Errno::EIO, "server death ok")
    };
    if expected == Errno::EINTR
        && raven_rt::sys::sigaction(
            30,
            &raven_abi::signal::SigAction {
                handler: interrupted as *const () as usize,
                ..raven_abi::signal::SigAction::default()
            },
        )
        .is_err()
    {
        return 1;
    }
    let file = match open(path, O_READ) {
        Ok(handle) => handle,
        Err(_) => {
            println!("s33: block open failed");
            return 1;
        }
    };
    match exec_probe(file) {
        Err(error) if error == expected => {
            // Exit closes the OFD through the deferred path. While the provider is
            // parked, no explicit CLOSE can be mistaken for an unwithdrawn PREAD.
            println!("s33: {marker}");
            0
        }
        other => {
            println!(
                "s33: internal exec returned {other:?}, wanted {}",
                expected.0
            );
            1
        }
    }
}
