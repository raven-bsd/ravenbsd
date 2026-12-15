// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Stack-buffered printing to standard streams and the explicit debug console.
//!
//! `print!`/`println!` write standard output (fd 1) and `eprint!`/`eprintln!` write standard error
//! (fd 2). The `console_print!` family writes the kernel debug console for early boot and service
//! diagnostics; normal user programs must not use it for their results.

use core::fmt;

use raven_abi::errno::Errno;

const BUFFER_SIZE: usize = 256;

/// Format into `args` and emit the bytes through `emit`, retrying partial writes.
pub(crate) fn write_formatted(
    args: fmt::Arguments<'_>,
    emit: &mut dyn FnMut(&[u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
    let mut writer = Writer {
        buffer: [0u8; BUFFER_SIZE],
        len: 0,
        emit,
        error: None,
    };
    let _ = fmt::write(&mut writer, args);
    writer.flush();
    match writer.error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// The runtime's standard-output entry point used by `print!` and `println!`.
pub fn _print(args: fmt::Arguments<'_>) {
    if let Err(error) = write_formatted(args, &mut |bytes| {
        crate::stdio::write_stdout(bytes).map(|()| bytes.len())
    }) {
        panic!("failed printing to stdout: {}", error.description());
    }
}

/// The runtime's standard-error entry point used by `eprint!` and `eprintln!`.
pub fn _eprint(args: fmt::Arguments<'_>) {
    let _ = write_formatted(args, &mut |bytes| {
        crate::stdio::write_stderr(bytes).map(|()| bytes.len())
    });
}

/// The explicit debug-console entry point used by `console_print!` and `console_println!`.
pub fn _console_print(args: fmt::Arguments<'_>) {
    let _ = write_formatted(args, &mut |bytes| {
        crate::stdio::console_write(bytes).map(|()| bytes.len())
    });
}

/// Write `text` to the debug console without invoking `core::fmt` formatting.
///
/// Use this for raw strings in code that must not depend on `Display` thunks; it emits the UTF-8
/// bytes directly through [`crate::sys::debug_write`]. User-facing command output uses
/// [`crate::stdio::write_stdout`].
pub fn write_str(text: &str) -> Result<usize, Errno> {
    write_str_with(text, &mut |bytes| crate::sys::debug_write(bytes))
}

pub(crate) fn write_str_with(
    text: &str,
    emit: &mut dyn FnMut(&[u8]) -> Result<usize, Errno>,
) -> Result<usize, Errno> {
    emit(text.as_bytes())
}

struct Writer<'a> {
    buffer: [u8; BUFFER_SIZE],
    len: usize,
    emit: &'a mut dyn FnMut(&[u8]) -> Result<usize, Errno>,
    error: Option<Errno>,
}

impl Writer<'_> {
    fn push(&mut self, byte: u8) {
        if let Some(slot) = self.buffer.get_mut(self.len) {
            *slot = byte;
            self.len += 1;
        }
        if byte == b'\n' || self.len == BUFFER_SIZE {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.len == 0 || self.error.is_some() {
            self.len = 0;
            return;
        }
        let mut offset = 0usize;
        while offset < self.len {
            let Some(chunk) = self.buffer.get(offset..self.len) else {
                break;
            };
            match (self.emit)(chunk) {
                Ok(0) => {
                    self.error = Some(Errno::EIO);
                    break;
                }
                Err(error) => {
                    self.error = Some(error);
                    break;
                }
                Ok(written) if written <= chunk.len() => offset += written,
                Ok(_) => {
                    self.error = Some(Errno::EIO);
                    break;
                }
            }
        }
        self.len = 0;
    }
}

impl fmt::Write for Writer<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.error.is_some() {
            return Err(fmt::Error);
        }
        for byte in text.bytes() {
            self.push(byte);
        }
        if self.error.is_some() {
            Err(fmt::Error)
        } else {
            Ok(())
        }
    }
}

/// Print to standard output (fd 1).
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::print::_print(core::format_args!($($arg)*))
    };
}

/// Print a line to standard output (fd 1).
#[macro_export]
macro_rules! println {
    () => {
        $crate::print::_print(core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::print::_print(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}

/// Print to standard error (fd 2).
#[macro_export]
macro_rules! eprint {
    ($($arg:tt)*) => {
        $crate::print::_eprint(core::format_args!($($arg)*))
    };
}

/// Print a line to standard error (fd 2).
#[macro_export]
macro_rules! eprintln {
    () => {
        $crate::print::_eprint(core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::print::_eprint(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}

/// Print to the kernel debug console for explicit boot/service diagnostics.
#[macro_export]
macro_rules! console_print {
    ($($arg:tt)*) => {
        $crate::print::_console_print(core::format_args!($($arg)*))
    };
}

/// Print a line to the kernel debug console for explicit boot/service diagnostics.
#[macro_export]
macro_rules! console_println {
    () => {
        $crate::print::_console_print(core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::print::_console_print(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}

/// Print diagnostic bytes to the kernel debug console without formatting.
#[macro_export]
macro_rules! console_eprint {
    ($($arg:tt)*) => {
        $crate::print::_console_print(core::format_args!($($arg)*))
    };
}

/// Print a diagnostic line to the kernel debug console without formatting.
#[macro_export]
macro_rules! console_eprintln {
    () => {
        $crate::print::_console_print(core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::print::_console_print(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(args: fmt::Arguments<'_>) -> Vec<Vec<u8>> {
        let mut chunks = Vec::new();
        write_formatted(args, &mut |bytes| {
            chunks.push(bytes.to_vec());
            Ok(bytes.len())
        })
        .expect("formatting succeeds");
        chunks
    }

    #[test]
    fn plain_text_is_one_chunk() {
        assert_eq!(collect(format_args!("hello")), vec![b"hello".to_vec()]);
    }

    #[test]
    fn newline_flushes_immediately() {
        assert_eq!(
            collect(format_args!("a\nb")),
            vec![b"a\n".to_vec(), b"b".to_vec()]
        );
    }

    #[test]
    fn long_text_is_chunked_at_256_bytes() {
        let text = "x".repeat(300);
        let chunks = collect(format_args!("{text}"));
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 256);
        assert_eq!(chunks[1].len(), 44);
    }

    #[test]
    fn partial_writes_are_retried() {
        let mut chunks = Vec::new();
        write_formatted(format_args!("abcdef"), &mut |bytes| {
            chunks.push(bytes[..1].to_vec());
            Ok(1)
        })
        .expect("partial writes retry");
        assert_eq!(chunks.concat(), b"abcdef");
    }

    #[test]
    fn errors_stop_emission_without_panicking() {
        let mut calls = 0;
        let result = write_formatted(format_args!("abc"), &mut |_| {
            calls += 1;
            Err(Errno::EIO)
        });
        assert_eq!(result, Err(Errno::EIO));
        assert_eq!(calls, 1);
    }

    #[test]
    fn formatting_covers_common_userland_argument_types() {
        let slice: &[u8] = &[1, 2];
        let option = Some(7u32);
        assert_eq!(
            collect(format_args!(
                "{} {} {:x} {:>8} {:?} {:?}",
                "str", 255u32, 255u32, 255u32, slice, option
            ))
            .concat(),
            b"str 255 ff      255 [1, 2] Some(7)"
        );
    }

    #[test]
    fn formatting_uses_dyn_trait_and_closure_dispatch() {
        trait Value {
            fn value(&self) -> u32;
        }
        struct Number(u32);
        impl Value for Number {
            fn value(&self) -> u32 {
                self.0
            }
        }
        let value: &dyn Value = &Number(7);
        let mut closure = |number: u32| number + value.value();
        let function: &mut dyn FnMut(u32) -> u32 = &mut closure;
        assert_eq!(function(1), 8);
    }

    #[test]
    fn raw_writer_does_not_interpret_format_placeholders() {
        let mut chunks = Vec::new();
        let written = write_str_with("{text} {}", &mut |bytes| {
            chunks.push(bytes.to_vec());
            Ok(bytes.len())
        })
        .unwrap();
        assert_eq!(written, 9);
        assert_eq!(chunks.concat(), b"{text} {}");
    }
}
