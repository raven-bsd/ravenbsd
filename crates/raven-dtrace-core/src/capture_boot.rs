// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fail-closed opt-in boot capture setting.

/// Boot capture activation, including malformed and duplicated settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootCapture {
    /// No tracing option was present.
    Off,
    /// Arm the storage-only preset for this many seconds.
    Storage(u8),
    /// Reject tracing settings and continue normal boot.
    Invalid,
}

/// Inspect the complete kernel-owned command line, not just its first matching key.
#[must_use]
pub fn parse(command_line: &str) -> BootCapture {
    let mut settings = command_line
        .split_ascii_whitespace()
        .filter(|token| *token == "dtrace" || token.starts_with("dtrace="));
    let Some(setting) = settings.next() else {
        return BootCapture::Off;
    };
    if settings.next().is_some() {
        return BootCapture::Invalid;
    }
    if setting == "dtrace=boot-fs" {
        return BootCapture::Storage(15);
    }
    let Some(value) = setting.strip_prefix("dtrace=boot-fs,") else {
        return BootCapture::Invalid;
    };
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return BootCapture::Invalid;
    }
    match value.parse::<u8>() {
        Ok(seconds @ 1..=60) => BootCapture::Storage(seconds),
        _ => BootCapture::Invalid,
    }
}

#[cfg(test)]
#[path = "capture_boot_ut.rs"]
mod tests;
