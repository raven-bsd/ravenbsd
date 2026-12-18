// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `less` pager.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use less::{Command, Pager, parse_args, run};
    use raven_abi::errno::Errno;
    use raven_abi::types::Handle;
    use raven_proto_tty::{
        TERMIOS_LEN, Termios, WINSIZE_LEN, decode_termios_response, decode_winsize_response,
        encode_get_termios_request, encode_get_winsize_request, encode_set_termios_request,
    };
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_scheme::Client;
    use raven_tool_core::error::{EXIT_ERROR, EXIT_OK, EXIT_USAGE, line};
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
            let guard = Self { handle, saved };
            let raw = less::terminal_settings(saved);
            let mut request = [0u8; TERMIOS_LEN];
            encode_set_termios_request(&raw, &mut request);
            let mut response = [0u8; TERMIOS_LEN];
            let count = Client::new().call(handle, &request, &mut response).ok()?;
            let applied = decode_termios_response(response.get(..count)?).ok()?;
            if applied != raw {
                return None;
            }
            Some(guard)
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

    struct TerminalPager {
        rows: usize,
    }

    fn terminal_rows() -> Option<usize> {
        let output = raven_rt::stdio::inherited_fd(1).ok().flatten()?;
        let mut request = [0; WINSIZE_LEN];
        let mut response = [0; WINSIZE_LEN];
        encode_get_winsize_request(&mut request);
        let count = Client::new()
            .call(output.handle, &request, &mut response)
            .ok()?;
        let size = decode_winsize_response(response.get(..count)?).ok()?;
        (size.row > 1).then(|| usize::from(size.row))
    }

    impl TerminalPager {
        fn read_byte(&self) -> Option<u8> {
            let mut byte = [0u8; 1];
            loop {
                match raven_rt::stdio::read_stdin(&mut byte) {
                    Ok(0) => return None,
                    Ok(_) => return Some(byte[0]),
                    Err(Errno::EINTR) => continue,
                    Err(_) => return None,
                }
            }
        }

        fn read_line(&mut self) -> Option<String> {
            let mut out = String::new();
            loop {
                let byte = self.read_byte()?;
                if byte == b'\n' || byte == b'\r' {
                    return Some(out);
                }
                if byte == 0x03 || byte == 0x7f {
                    return None;
                }
                if out.len() < 128 {
                    out.push(char::from(byte));
                    let _ = raven_rt::write_stdout(&[byte]);
                }
            }
        }
    }

    impl Pager for TerminalPager {
        fn rows(&self) -> usize {
            self.rows
        }

        fn is_tty(&self) -> bool {
            true
        }

        fn write(&mut self, text: &str) {
            let _ = raven_rt::write_stdout(text.as_bytes());
        }

        fn read_command(&mut self) -> Option<Command> {
            let byte = self.read_byte()?;
            match byte {
                b'q' | b'Q' | 0x03 => Some(Command::Quit),
                b' ' | b'f' => Some(Command::PageDown),
                b'b' => Some(Command::PageUp),
                b'j' | b'\n' => Some(Command::Down),
                b'k' => Some(Command::Up),
                b'g' => Some(Command::Home),
                b'G' => Some(Command::End),
                b'n' => Some(Command::Next),
                b'/' => {
                    let _ = raven_rt::write_stdout(b"/");
                    self.read_line().map(Command::Search)
                }
                0x1b => {
                    let second = self.read_byte()?;
                    if second != b'[' {
                        return Some(Command::Down);
                    }
                    match self.read_byte()? {
                        b'A' => Some(Command::Up),
                        b'B' => Some(Command::Down),
                        b'C' => Some(Command::PageDown),
                        b'D' => Some(Command::PageUp),
                        _ => Some(Command::Down),
                    }
                }
                _ => Some(Command::Down),
            }
        }
    }

    fn main(args: raven_rt::Args) -> i32 {
        let options = match parse_args(args.iter().skip(1).map(ToString::to_string)) {
            Ok(options) => options,
            Err(_) => {
                raven_rt::eprintln!("usage: less [file ...]");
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
                        raven_rt::eprintln!("less: stdin: {}", error.description());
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
                        raven_rt::eprintln!("{}", line("less", path, error));
                        return EXIT_ERROR;
                    }
                }
            }
        }
        let guard = if raven_rt::stdio::is_tty(1) {
            TerminalGuard::enable()
        } else {
            None
        };
        if guard.is_some() {
            let mut pager = TerminalPager {
                rows: terminal_rows().unwrap_or(23),
            };
            run(&text, &mut pager);
            drop(guard);
        } else {
            let _ = raven_rt::write_stdout(text.as_bytes());
        }
        EXIT_OK
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
