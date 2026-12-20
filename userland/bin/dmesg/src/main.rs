// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `dmesg` utility: read `log:` from the oldest retained record and write it to the
//! debug console.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
mod program {
    use raven_dmesg::{Action, parse_args};
    use raven_proto_fs::O_RDONLY;
    use raven_rt::entry;

    entry!(main);

    const TOOL: &str = "dmesg";

    fn print_log(follow: bool, display: bool) -> Result<(), raven_abi::errno::Errno> {
        let mut file = raven_rt::fs::open("log:", O_RDONLY)?;
        let mut buffer = [0; 4096];
        loop {
            let length = file.read(&mut buffer)?;
            if length == 0 {
                if !follow {
                    return Ok(());
                }
                raven_rt::nanosleep(1_000_000_000)?;
            } else if display {
                raven_rt::write_stdout(&buffer[..length])?;
            }
        }
    }

    fn main(args: raven_rt::Args) -> i32 {
        let action = match parse_args(args.iter().skip(1)) {
            Ok(action) => action,
            Err(error) => {
                raven_rt::eprintln!("{error}");
                return 2;
            }
        };
        if let Err(error) = print_log(action == Action::Follow, action != Action::Selftest) {
            raven_rt::eprintln!("{TOOL}: {}", error.description());
            return 1;
        }
        if action == Action::Selftest {
            raven_rt::println!("{TOOL}: selftest ok");
        }
        0
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
