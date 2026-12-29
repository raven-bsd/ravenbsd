// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Argument parsing and report formatting for `play`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::string::{String, ToString};
use raven_abi::errno::Errno;

mod decode;
pub use decode::decode;

/// During boot the audio scheme may appear before the first USB poll.
/// A platform default is ready immediately. A preferred USB device must
/// be active and match the requested identity.
pub fn boot_route_ready(status: &[u8; 21]) -> bool {
    status[13..21] == [0; 8] || (status[4] == 3 && status[5..13] == status[13..21])
}

#[test]
fn boot_output_waits_only_for_a_preferred_usb_device() {
    let mut status = [0; 21];
    status[4] = 1;
    assert!(boot_route_ready(&status));
    status[13] = 9;
    assert!(!boot_route_ready(&status));
    status[4] = 3;
    status[5] = 8;
    assert!(!boot_route_ready(&status));
    status[5] = 9;
    assert!(boot_route_ready(&status));
}

/// Parsed `play` options.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Options {
    /// WAV or MP3 path.
    pub path: String,
}

/// Parse the operands (without `argv[0]`).
pub fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut path = None;
    for arg in args {
        if arg == "--help" || arg == "-h" {
            return Err("usage: play <file.wav|file.mp3>".to_string());
        }
        if arg.starts_with('-') {
            return Err(alloc::format!("play: unknown option `{arg}`"));
        }
        if path.is_some() {
            return Err("usage: play <file.wav|file.mp3>".to_string());
        }
        path = Some(arg.clone());
    }
    let Some(path) = path else {
        return Err("usage: play <file.wav|file.mp3>".to_string());
    };
    Ok(Options { path })
}

/// Human summary of the decoded audio.
#[must_use]
pub fn summary(frames: usize, rate: u32, channels: u16) -> String {
    alloc::format!(
        "play: ok {frames} frames, {rate} Hz, {channels} channel{}",
        if channels == 1 { "" } else { "s" }
    )
}

#[cfg(test)]
#[path = "play_ut.rs"]
mod tests;
