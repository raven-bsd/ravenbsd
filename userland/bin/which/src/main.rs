// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `which` utility.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use raven_proto_fs::{S_IFMT, S_IFREG};
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_tool_core::error::{EXIT_ERROR, EXIT_OK, EXIT_USAGE};
    use raven_tool_core::path::with_file_scheme;

    entry!(main);

    struct Options {
        all: bool,
        names: Vec<String>,
    }

    fn parse(args: &[&str]) -> Result<Options, ()> {
        let mut all = false;
        let mut names = Vec::new();
        let mut options = true;
        for argument in args {
            if options && *argument == "--" {
                options = false;
                continue;
            }
            if options && *argument == "-a" {
                all = true;
                continue;
            }
            if options && argument.starts_with('-') && argument.len() > 1 {
                return Err(());
            }
            names.push(ToString::to_string(argument));
        }
        if names.is_empty() {
            return Err(());
        }
        Ok(Options { all, names })
    }

    fn executable(path: &str) -> bool {
        match fs::stat(&with_file_scheme(&fs::resolve(path))) {
            Ok(stat) => stat.mode & S_IFMT == S_IFREG && stat.mode & 0o111 != 0,
            Err(_) => false,
        }
    }

    fn search(name: &str, path: &str, all: bool) -> bool {
        if name.contains('/') {
            if executable(name) {
                let _ = raven_rt::println!("{name}");
                return true;
            }
            return false;
        }
        let mut found = false;
        for directory in path.split(':') {
            if directory.is_empty() {
                continue;
            }
            let candidate = format!("{}/{}", directory.trim_end_matches('/'), name);
            if executable(&candidate) {
                let _ = raven_rt::println!("{candidate}");
                found = true;
                if !all {
                    break;
                }
            }
        }
        found
    }

    fn main(args: raven_rt::Args) -> i32 {
        let raw: Vec<&str> = args.iter().skip(1).collect();
        let options = match parse(&raw) {
            Ok(options) => options,
            Err(()) => {
                raven_rt::eprintln!("usage: which [-a] [--] program ...");
                return EXIT_USAGE;
            }
        };
        let path = args
            .env_get("PATH")
            .unwrap_or("/bin:/sbin:/usr/bin:/usr/sbin");
        let mut status = EXIT_OK;
        for name in &options.names {
            if !search(name, path, options.all) {
                status = EXIT_ERROR;
            }
        }
        status
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
