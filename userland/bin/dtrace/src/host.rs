// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-only bounded offline report entry point.

use std::io::{self, BufRead, Write};

use raven_dtrace_user::{
    capture_args::{self, Command},
    capture_report::{Capture, Health, Transcript},
};

/// Report complete capture sections without buffering an entire serial log.
pub fn report(
    mut input: impl BufRead,
    mut output: impl Write,
    root: Option<u64>,
) -> io::Result<i32> {
    let mut transcript = Transcript::default();
    let mut count = 0u64;
    let mut status = 0;
    while let Some(line) = bounded_line(&mut input)? {
        if let Some(capture) = transcript.push(&line) {
            emit(&capture, &mut output, root)?;
            count += 1;
            if capture.health != Health::Clean {
                status = 3;
            }
        }
    }
    if let Some(capture) = transcript.finish() {
        emit(&capture, &mut output, root)?;
        count += 1;
        if capture.health != Health::Clean {
            status = 3;
        }
    }
    if count == 0 {
        writeln!(output, "no DTrace capture")?;
        status = 1;
    }
    output.flush()?;
    Ok(status)
}

// Keep at most one byte more than the maximum frame while draining the rest of a
// damaged line; never allocate proportional to an untrusted serial line length.
fn bounded_line(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::with_capacity(257);
    let mut seen = false;
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            return Ok(seen.then_some(line));
        }
        seen = true;
        let newline = chunk.iter().position(|&b| b == b'\n');
        let take = newline.map_or(chunk.len(), |index| index + 1);
        let retain = take.min(257 - line.len());
        line.extend_from_slice(&chunk[..retain]);
        input.consume(take);
        if newline.is_some() {
            return Ok(Some(line));
        }
    }
}

fn emit(capture: &Capture, output: &mut impl Write, root: Option<u64>) -> io::Result<()> {
    struct Sink<'a, W> {
        writer: &'a mut W,
        error: Option<io::Error>,
    }
    impl<W: Write> std::fmt::Write for Sink<'_, W> {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            match self.writer.write_all(text.as_bytes()) {
                Ok(()) => Ok(()),
                Err(error) => {
                    self.error = Some(error);
                    Err(std::fmt::Error)
                }
            }
        }
    }
    let mut sink = Sink {
        writer: output,
        error: None,
    };
    capture.render(&mut sink, root).map_err(|_| {
        sink.error
            .unwrap_or_else(|| io::Error::other("report formatting failed"))
    })
}

/// Dispatch the host binary. Live capture is a guest command.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    match capture_args::parse(&borrowed) {
        Ok(Command::Report(path, root)) => {
            let result = std::fs::File::open(path)
                .and_then(|file| report(io::BufReader::new(file), io::stdout().lock(), root));
            match result {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("dtrace: report: {error}");
                    1
                }
            }
        }
        Ok(Command::Help) => {
            println!(
                "usage: dtrace report SERIAL_LOG [--root ROOT_ID]\nlive capture runs inside RavenBSD"
            );
            0
        }
        _ => {
            eprintln!("usage: dtrace report SERIAL_LOG [--root ROOT_ID]");
            2
        }
    }
}

#[cfg(test)]
#[path = "host_ut.rs"]
mod tests;
