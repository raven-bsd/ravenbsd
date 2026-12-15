// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `grep` utility.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use raven_grep::{compile, parse, process};
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_tool_core::error::{EXIT_ERROR, EXIT_OK, EXIT_USAGE, line, usage};
    use raven_tool_core::path::with_file_scheme;

    entry!(main);

    fn main(args: raven_rt::Args) -> i32 {
        let mut options = match parse(args.iter().skip(1)) {
            Ok(options) => options,
            Err(_) => {
                raven_rt::eprintln!(
                    "{}",
                    usage(
                        "grep",
                        "[-i -v -n -l -q -c -E -F] [--color[=WHEN]] pattern [file ...]"
                    )
                );
                return EXIT_USAGE;
            }
        };
        options.grep_colors = args.env_get("GREP_COLORS");
        options.term_dumb = args.env_get("TERM") == Some("dumb");
        options.no_color = args.env_get("NO_COLOR").is_some();
        options.clicolor_zero = args.env_get("CLICOLOR") == Some("0");
        let regex = match compile(&options) {
            Ok(regex) => regex,
            Err(_) => {
                raven_rt::eprintln!("grep: invalid regular expression");
                return EXIT_USAGE;
            }
        };
        let inputs: alloc::vec::Vec<&str> = if options.files.is_empty() {
            alloc::vec!["-"]
        } else {
            options.files.clone()
        };
        let show_name = inputs.len() > 1;
        let mut matched = false;
        for path in &inputs {
            let (name, data) = if *path == "-" {
                let data = match read_stdin() {
                    Ok(data) => data,
                    Err(error) => {
                        raven_rt::eprintln!("{}", line("grep", "(standard input)", error));
                        return EXIT_ERROR;
                    }
                };
                (Some("(standard input)"), data)
            } else {
                let data = match read(path) {
                    Ok(data) => data,
                    Err(error) => {
                        raven_rt::eprintln!("{}", line("grep", path, error));
                        return EXIT_ERROR;
                    }
                };
                (Some(*path), data)
            };
            match process(&regex, name, show_name, &data, &options) {
                Ok(report) => {
                    matched |= report.matched;
                    for text in report.output {
                        raven_rt::println!("{text}");
                    }
                }
                Err(_) => {
                    raven_rt::eprintln!("grep: invalid regular expression");
                    return EXIT_USAGE;
                }
            }
        }
        if matched { EXIT_OK } else { 1 }
    }

    fn read(path: &str) -> Result<alloc::vec::Vec<u8>, raven_tool_core::Errno> {
        fs::read_to_vec(&with_file_scheme(&fs::resolve(path)))
    }

    fn read_stdin() -> Result<alloc::vec::Vec<u8>, raven_tool_core::Errno> {
        let mut data = alloc::vec::Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match raven_rt::stdio::read_stdin(&mut buffer) {
                Ok(0) => return Ok(data),
                Ok(count) => data.extend_from_slice(&buffer[..count]),
                Err(raven_tool_core::Errno::EINTR) => {}
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
