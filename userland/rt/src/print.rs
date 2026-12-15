// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Stack-buffered printing to standard streams and native system logging.
//!
//! `print!`/`println!` write standard output (fd 1) and `eprint!`/`eprintln!` write standard error
//! (fd 2). The legacy `console_print!` family carries early boot and service diagnostics through
//! native logging; the kernel owns boot presentation and the console handoff.

use core::fmt;

use raven_abi::errno::Errno;

const BUFFER_SIZE: usize = 256;

/// Format into `args` and emit the bytes through `emit`, retrying partial writes.
pub(crate) fn write_formatted(
    args: fmt::Arguments<'_>,
    emit: &mut dyn FnMut(&[u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
    write_formatted_limit::<BUFFER_SIZE>(args, emit)
}

fn write_formatted_limit<const N: usize>(
    args: fmt::Arguments<'_>,
    emit: &mut dyn FnMut(&[u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
    let mut writer = Writer {
        buffer: [0u8; N],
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

/// Boot/service diagnostics. The kernel retains them and owns the console handoff.
pub fn _console_print(args: fmt::Arguments<'_>) {
    let _ = write_formatted_limit::<1024>(args, &mut |bytes| crate::sys::log_write(bytes));
}

/// Write `text` to native logging without invoking `core::fmt` formatting.
///
/// Use this for raw strings in code that must not depend on `Display` thunks; it emits the UTF-8
/// bytes through [`crate::sys::log_write`]. User-facing command output uses
/// [`crate::stdio::write_stdout`].
pub fn write_str(text: &str) -> Result<usize, Errno> {
    write_str_with(text, &mut |bytes| {
        let mut total = 0usize;
        for chunk in bytes.chunks(1024) {
            total = total.saturating_add(crate::sys::log_write(chunk)?);
        }
        Ok(total)
    })
}

pub(crate) fn write_str_with(
    text: &str,
    emit: &mut dyn FnMut(&[u8]) -> Result<usize, Errno>,
) -> Result<usize, Errno> {
    emit(text.as_bytes())
}

struct Writer<'a, const N: usize> {
    buffer: [u8; N],
    len: usize,
    emit: &'a mut dyn FnMut(&[u8]) -> Result<usize, Errno>,
    error: Option<Errno>,
}

impl<const N: usize> Writer<'_, N> {
    fn push(&mut self, byte: u8) {
        if let Some(slot) = self.buffer.get_mut(self.len) {
            *slot = byte;
            self.len += 1;
        }
        if byte == b'\n' || self.len == N {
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

impl<const N: usize> fmt::Write for Writer<'_, N> {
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

/// Log a boot/service diagnostic line.
#[macro_export]
macro_rules! console_println {
    () => {
        $crate::print::_console_print(core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::print::_console_print(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}

/// Log diagnostic bytes.
#[macro_export]
macro_rules! console_eprint {
    ($($arg:tt)*) => {
        $crate::print::_console_print(core::format_args!($($arg)*))
    };
}

/// Log a diagnostic line.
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
#[path = "print_ut.rs"]
mod tests;
