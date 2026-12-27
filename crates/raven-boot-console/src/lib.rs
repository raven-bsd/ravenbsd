// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Allocation-free boot diagnostic presentation and console handoff.

#![no_std]
#![forbid(unsafe_code)]

use core::fmt::{self, Write};

pub mod queue;
pub mod tx;

/// Width used when a sink has not supplied usable terminal geometry.
pub const DEFAULT_COLUMNS: usize = 80;
/// Timestamp, component field and separators occupy this many visible columns.
const PREFIX_COLUMNS: usize = 28;

/// Console presentation state, protected by the caller's console lock.
pub struct Console {
    booting: bool,
    columns: usize,
    wrap: bool,
    /// Keep diagnostic output on the console after handoff.
    pub debug: bool,
    /// Use ASCII rules for terminals without UTF-8 support.
    pub ascii: bool,
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

impl Console {
    /// Start a boot enclosure; the loader emits its heading.
    pub const fn new() -> Self {
        Self::with_columns(DEFAULT_COLUMNS)
    }

    /// A serial stream has no known text geometry. Preserve record boundaries
    /// for log readers and let the attached terminal handle visual wrapping.
    pub const fn serial() -> Self {
        Self {
            wrap: false,
            ..Self::new()
        }
    }

    /// Use the sink's usable text columns, excluding margins and font scaling.
    ///
    /// Unknown widths, or widths that cannot fit the prefix plus one message character,
    /// retain the 80-column fallback. Like NetBSD wsemul_vt100_init's `type->ncols`,
    /// this is the display's text geometry, not its physical pixel width.
    pub const fn with_columns(columns: usize) -> Self {
        Self {
            booting: true,
            wrap: true,
            columns: if columns > PREFIX_COLUMNS {
                columns
            } else {
                DEFAULT_COLUMNS
            },
            debug: false,
            ascii: false,
        }
    }

    /// Print the title and opening rule at this sink's width.
    pub fn heading(&self, out: &mut impl Write) -> fmt::Result {
        out.write_str("\x1b[1;36mR A V E N   B S D\x1b[0m\r\n")?;
        rule(out, self.ascii, self.columns)
    }

    /// Emit one diagnostic, or leave it exclusively in the retained log.
    pub fn diagnostic(&self, out: &mut impl Write, ms: u64, body: &[u8]) -> fmt::Result {
        self.diagnostic_at(out, ms, raven_cmdline::LogLevel::Info, body)
    }

    /// Render a diagnostic using the producer's severity without printing a level label.
    pub fn diagnostic_at(
        &self,
        out: &mut impl Write,
        ms: u64,
        level: raven_cmdline::LogLevel,
        body: &[u8],
    ) -> fmt::Result {
        if self.debug || !self.booting {
            if self.debug {
                out.write_str(core::str::from_utf8(body).unwrap_or("?"))?;
                if !body.ends_with(b"\n") {
                    out.write_char('\n')?;
                }
            }
            return Ok(());
        }
        let body = body.strip_suffix(b"\n").unwrap_or(body);
        let color = status_color(level);
        for line in body.split(|byte| *byte == b'\n') {
            let (name, message) = match line.iter().position(|byte| *byte == b':') {
                Some(index) if index > 0 && index <= 18 => (
                    line.get(..index).unwrap_or_default(),
                    line.get(index.saturating_add(1)..).unwrap_or_default(),
                ),
                _ => (&b"kernel"[..], line),
            };
            let message = message.strip_prefix(b" ").unwrap_or(message);
            // Sanitized bytes are exactly one terminal column each. The retained log is never
            // sanitized or truncated; only its boot presentation is bounded.
            let width = if self.wrap {
                self.columns - PREFIX_COLUMNS
            } else {
                message.len().max(1)
            };
            let mut chunks = message.chunks(width).peekable();
            loop {
                let part = chunks.next().unwrap_or_default();
                let cs = ms.min(999_990) / 10;
                write!(
                    out,
                    "\x1b[2m{:03}.{:02}\x1b[0m  \x1b[36m",
                    cs / 100,
                    cs % 100
                )?;
                for byte in name {
                    out.write_char(printable(*byte))?;
                }
                for _ in name.len()..18 {
                    out.write_char(' ')?;
                }
                out.write_str("\x1b[0m  ")?;
                out.write_str(color)?;
                for byte in part {
                    out.write_char(printable(*byte))?;
                }
                if !color.is_empty() {
                    out.write_str("\x1b[0m")?;
                }
                out.write_str("\r\n")?;
                if chunks.peek().is_none() {
                    break;
                }
            }
        }
        Ok(())
    }

    /// End the enclosure before a terminal owner is started.
    pub fn finish(&mut self, out: &mut impl Write) -> fmt::Result {
        if !self.booting {
            return Ok(());
        }
        self.booting = false;
        rule(out, self.ascii, self.columns)
    }
}

fn status_color(level: raven_cmdline::LogLevel) -> &'static str {
    use raven_cmdline::LogLevel;
    match level {
        LogLevel::Error => "\x1b[31m",
        LogLevel::Warn => "\x1b[33m",
        LogLevel::Info | LogLevel::Debug => "",
    }
}

/// Print the first lines of a boot.
pub fn heading(out: &mut impl Write, ascii: bool) -> fmt::Result {
    let mut console = Console::new();
    console.ascii = ascii;
    console.heading(out)
}

fn rule(out: &mut impl Write, ascii: bool, columns: usize) -> fmt::Result {
    out.write_str("\x1b[2m")?;
    for _ in 0..columns {
        out.write_str(if ascii { "-" } else { "─" })?;
    }
    out.write_str("\x1b[0m\r\n")
}

fn printable(byte: u8) -> char {
    if byte.is_ascii_graphic() || byte == b' ' {
        char::from(byte)
    } else {
        '?'
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;

#[cfg(test)]
#[path = "queue_ut.rs"]
mod queue_tests;
