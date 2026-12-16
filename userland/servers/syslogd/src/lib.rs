// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure line-routing and rotation policy for `syslogd`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

/// Maximum size of each log file before rotating to the single `.1` backup.
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// Destination file for one log line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    /// `/var/log/messages`
    Messages,
    /// `/var/log/auth.log`
    Auth,
}

impl Destination {
    /// Path relative to the root filesystem.
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::Messages => "/var/log/messages",
            Self::Auth => "/var/log/auth.log",
        }
    }

    /// Backup path used when the file reaches [`MAX_LOG_BYTES`].
    #[must_use]
    pub const fn backup(self) -> &'static str {
        match self {
            Self::Messages => "/var/log/messages.1",
            Self::Auth => "/var/log/auth.log.1",
        }
    }
}

/// Extract a syslog priority from the first `<N>` record marker in `line`.
#[must_use]
pub fn priority(line: &[u8]) -> Option<u8> {
    let limit = line.len().min(256);
    let slice = line.get(..limit)?;
    let mut index = 0usize;
    while index < slice.len() {
        if slice[index] == b'<' {
            let mut end = index + 1;
            while end < slice.len() && end < index + 4 && slice[end].is_ascii_digit() {
                end += 1;
            }
            if end > index + 1 && slice.get(end) == Some(&b'>') {
                let digits = core::str::from_utf8(slice.get(index + 1..end)?).ok()?;
                if let Ok(value) = digits.parse::<u16>() {
                    return u8::try_from(value).ok().filter(|value| *value <= 191);
                }
            }
        }
        index += 1;
    }
    None
}

/// Route authentication facilities (auth/authpriv) to the auth log; everything else goes to
/// `/var/log/messages`.
#[must_use]
pub fn destination(line: &[u8]) -> Destination {
    match priority(line) {
        Some(value) if matches!(value >> 3, 4 | 10) => Destination::Auth,
        _ => Destination::Messages,
    }
}

/// True when appending `incoming` bytes to a file of `current` bytes requires rotation.
#[must_use]
pub const fn rotation_needed(current: u64, incoming: usize) -> bool {
    current != 0 && current.saturating_add(incoming as u64) > MAX_LOG_BYTES
}

/// Split the next complete line from `buffer`, returning it including its newline.
///
/// An overlong unterminated fragment is returned once it reaches the caller's hard cap so a
/// malformed producer cannot make the logger hold unbounded memory.
#[must_use]
pub fn take_line(buffer: &mut alloc::vec::Vec<u8>, cap: usize) -> Option<alloc::vec::Vec<u8>> {
    if buffer.is_empty() {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|index| index + 1)
        .or_else(|| (buffer.len() >= cap).then_some(cap))?;
    let line = buffer.drain(..end).collect();
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn auth_and_authpriv_route_to_auth_log() {
        assert_eq!(
            destination(b"<38>1.0 sshd: accepted password\n"),
            Destination::Auth
        );
        assert_eq!(
            destination(b"123.456 logger: <86>authpriv event\n"),
            Destination::Auth
        );
        assert_eq!(
            destination(b"123.456 svcd: started\n"),
            Destination::Messages
        );
    }

    #[test]
    fn priority_is_bounded() {
        assert_eq!(priority(b"<38>x"), Some(38));
        assert_eq!(priority(b"<999>x"), None);
        assert_eq!(priority(b"plain"), None);
    }

    #[test]
    fn rotation_stays_bounded() {
        assert!(!rotation_needed(0, MAX_LOG_BYTES as usize));
        assert!(!rotation_needed(MAX_LOG_BYTES - 10, 5));
        assert!(rotation_needed(MAX_LOG_BYTES - 4, 5));
    }

    #[test]
    fn line_splitter_handles_partial_and_overlong_input() {
        let mut buffer = Vec::from(&b"one\ntwo"[..]);
        assert_eq!(take_line(&mut buffer, 16), Some(b"one\n".to_vec()));
        assert_eq!(take_line(&mut buffer, 16), None);
        let mut long = alloc::vec![b'x'; 20];
        assert_eq!(take_line(&mut long, 16).map(|line| line.len()), Some(16));
    }
}
