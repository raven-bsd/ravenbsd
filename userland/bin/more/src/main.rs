// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `more` utility.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use more::{Pager, page, parse_args};
    use raven_abi::errno::Errno;
    use raven_abi::types::Handle;
    use raven_proto_tty::{
        TERMIOS_LEN, Termios, decode_termios_response, encode_get_termios_request,
        encode_set_termios_request,
    };
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_scheme::Client;
    use raven_tool_core::error::{EXIT_ERROR, EXIT_OK, EXIT_USAGE, line, usage};
    use raven_tool_core::path::with_file_scheme;

    entry!(main);

    struct TerminalGuard {
        handle: Handle,
        saved: Termios,
    }

    impl TerminalGuard {
        fn enable() -> Option<Self> {
            let entry = raven_rt::stdio::inherited_fd(0).ok().flatten()?;
            let handle = entry.handle;
            let mut request = [0u8; TERMIOS_LEN];
            encode_get_termios_request(&mut request);
            let mut response = [0u8; TERMIOS_LEN];
            let count = Client::new().call(handle, &request, &mut response).ok()?;
            let saved = decode_termios_response(response.get(..count)?).ok()?;
            let mut raw = saved;
            raw.make_raw();
            let mut request = [0u8; TERMIOS_LEN];
            encode_set_termios_request(&raw, &mut request);
            let mut response = [0u8; TERMIOS_LEN];
            let count = Client::new().call(handle, &request, &mut response).ok()?;
            let applied = decode_termios_response(response.get(..count)?).ok()?;
            if applied != raw {
                return None;
            }
            Some(Self { handle, saved })
        }
    }

    impl Drop for TerminalGuard {
        fn drop(&mut self) {
            let mut request = [0u8; TERMIOS_LEN];
            encode_set_termios_request(&self.saved, &mut request);
            let mut response = [0u8; TERMIOS_LEN];
            let _ = Client::new().call(self.handle, &request, &mut response);
        }
    }

    struct ConsolePager {
        tty: bool,
    }

    impl Pager for ConsolePager {
        fn is_tty(&self) -> bool {
            self.tty
        }

        fn write(&mut self, text: &str) {
            let _ = raven_rt::write_stdout(text.as_bytes());
        }

        fn read_command(&mut self) -> Option<char> {
            let mut buffer = [0u8; 1];
            loop {
                match raven_rt::stdio::read_stdin(&mut buffer) {
                    Ok(0) => return None,
                    Ok(_) => {
                        let byte = buffer[0];
                        return Some(if byte == 0x03 { 'q' } else { char::from(byte) });
                    }
                    Err(Errno::EINTR) => continue,
                    Err(_) => return None,
                }
            }
        }
    }

    fn main(args: raven_rt::Args) -> i32 {
        let options = match parse_args(args.iter().skip(1).map(ToString::to_string)) {
            Ok(options) => options,
            Err(_) => {
                raven_rt::eprintln!("{}", usage("more", "[-n lines] file ..."));
                return EXIT_USAGE;
            }
        };
        let mut text = String::new();
        if options.files.is_empty() {
            let mut data = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                match raven_rt::stdio::read_stdin(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => data.extend_from_slice(buffer.get(..count).unwrap_or(&[])),
                    Err(Errno::EINTR) => continue,
                    Err(error) => {
                        raven_rt::eprintln!("more: stdin: {}", error.description());
                        return EXIT_ERROR;
                    }
                }
            }
            text.push_str(&String::from_utf8_lossy(&data));
        } else {
            for path in &options.files {
                match fs::read_to_vec(&with_file_scheme(&fs::resolve(path))) {
                    Ok(data) => text.push_str(&String::from_utf8_lossy(&data)),
                    Err(error) => {
                        raven_rt::eprintln!("{}", line("more", path, error));
                        return EXIT_ERROR;
                    }
                }
            }
        }
        let guard = TerminalGuard::enable();
        let tty = guard.is_some();
        let mut pager = ConsolePager { tty };
        let _ = page(&text, options.page, &mut pager);
        drop(guard);
        EXIT_OK
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
