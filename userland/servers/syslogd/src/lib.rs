// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure line-routing and rotation policy for `syslogd`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::format;
use alloc::string::String;

/// Default maximum size of each log file before rotating.
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// Default rotation size in MiB.
pub const DEFAULT_ROTATE_AFTER_MB: u32 = 1;

/// Default number of old copies kept for each log file.
pub const DEFAULT_KEEP_COPIES: u32 = 1;

/// Smallest accepted rotation size in MiB.
pub const MIN_ROTATE_AFTER_MB: u32 = 1;

/// Largest accepted rotation size in MiB.
pub const MAX_ROTATE_AFTER_MB: u32 = 100;

/// Smallest accepted old-copy count.
pub const MIN_KEEP_COPIES: u32 = 1;

/// Largest accepted old-copy count.
pub const MAX_KEEP_COPIES: u32 = 10;

/// Maximum combined disk budget for both log files in bytes.
pub const MAX_TOTAL_LOG_BYTES: u64 = 512 * 1024 * 1024;

/// Preset rotation sizes offered by setup, in MiB.
pub const ROTATE_AFTER_MB_PRESETS: [u32; 4] = [1, 5, 10, 25];

/// Preset old-copy counts offered by setup.
pub const KEEP_COPIES_PRESETS: [u32; 4] = [1, 2, 3, 5];

/// Location of the rotation configuration drop-in.
pub const ROTATION_CONFIG_PATH: &str = "/etc/raven/conf.d/syslogd.toml";

/// Highest numbered backup inspected when cleaning stale rotated files.
pub const MAX_PRUNE_INDEX: u32 = 64;

/// Rotation policy for both persistent log files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RotationConfig {
    /// Size in MiB at which a log file rotates.
    pub rotate_after_mb: u32,
    /// Number of old copies kept for each log file.
    pub keep_copies: u32,
}

impl Default for RotationConfig {
    fn default() -> Self {
        Self {
            rotate_after_mb: DEFAULT_ROTATE_AFTER_MB,
            keep_copies: DEFAULT_KEEP_COPIES,
        }
    }
}

impl RotationConfig {
    /// Canonical path of the rotation configuration drop-in.
    pub const PATH: &'static str = ROTATION_CONFIG_PATH;

    /// Construct and validate a rotation policy.
    pub fn new(rotate_after_mb: u32, keep_copies: u32) -> Result<Self, String> {
        if !(MIN_ROTATE_AFTER_MB..=MAX_ROTATE_AFTER_MB).contains(&rotate_after_mb) {
            return Err(format!(
                "rotation size must be {MIN_ROTATE_AFTER_MB}–{MAX_ROTATE_AFTER_MB} MB"
            ));
        }
        if !(MIN_KEEP_COPIES..=MAX_KEEP_COPIES).contains(&keep_copies) {
            return Err(format!(
                "old copies must be {MIN_KEEP_COPIES}–{MAX_KEEP_COPIES}"
            ));
        }
        let total_bytes = Self {
            rotate_after_mb,
            keep_copies,
        }
        .total_limit_bytes();
        if total_bytes > MAX_TOTAL_LOG_BYTES {
            let total_mb = total_bytes / (1024 * 1024);
            let limit_mb = MAX_TOTAL_LOG_BYTES / (1024 * 1024);
            return Err(format!(
                "logs would use up to {total_mb} MB; maximum is {limit_mb} MB"
            ));
        }
        Ok(Self {
            rotate_after_mb,
            keep_copies,
        })
    }

    /// Maximum bytes in one current log file before rotation.
    #[must_use]
    pub const fn max_bytes(&self) -> u64 {
        (self.rotate_after_mb as u64) * 1024 * 1024
    }

    /// Maximum bytes used by current files and all old copies for both logs.
    #[must_use]
    pub const fn total_limit_bytes(&self) -> u64 {
        2 * (self.keep_copies as u64 + 1) * self.max_bytes()
    }

    /// Parse the strict `[syslogd]` drop-in subset used by `syslogd` and setup.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut in_syslogd = false;
        let mut rotate_after = None;
        let mut keep_copies = None;
        for (index, raw) in text.lines().enumerate() {
            let line_no = index + 1;
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if let Some(header) = line.strip_prefix('[') {
                let header = header
                    .strip_suffix(']')
                    .ok_or_else(|| format!("line {line_no}: unterminated section header"))?;
                if header.trim() != "syslogd" {
                    return Err(format!(
                        "line {line_no}: unknown section `[{}]`",
                        header.trim()
                    ));
                }
                in_syslogd = true;
                continue;
            }
            if !in_syslogd {
                return Err(format!(
                    "line {line_no}: key is outside the `[syslogd]` section"
                ));
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| format!("line {line_no}: missing `=`"))?;
            let key = key.trim();
            let value = value.trim();
            match key {
                "rotate_after" => {
                    if rotate_after.is_some() {
                        return Err(format!("line {line_no}: duplicate key `rotate_after`"));
                    }
                    rotate_after = Some(parse_rotate_after(value, line_no)?);
                }
                "keep_copies" => {
                    if keep_copies.is_some() {
                        return Err(format!("line {line_no}: duplicate key `keep_copies`"));
                    }
                    keep_copies = Some(parse_keep_copies(value, line_no)?);
                }
                "" => return Err(format!("line {line_no}: missing key")),
                other => return Err(format!("line {line_no}: unknown key `{other}`")),
            }
        }
        Self::new(
            rotate_after.unwrap_or(DEFAULT_ROTATE_AFTER_MB),
            keep_copies.unwrap_or(DEFAULT_KEEP_COPIES),
        )
        .map_err(|message| format!("invalid rotation configuration: {message}"))
    }

    /// Render the canonical drop-in text managed by Raven Setup.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            "# SPDX-License-Identifier: BSD-3-Clause\n\
             # Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors\n\
             # Managed by Raven Setup Telemetry.\n\n\
             [syslogd]\n\
             rotate_after = \"{} MiB\"\n\
             keep_copies = {}\n",
            self.rotate_after_mb, self.keep_copies
        )
    }
}

fn parse_rotate_after(value: &str, line_no: usize) -> Result<u32, String> {
    let quoted = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .ok_or_else(|| {
            format!("line {line_no}: `rotate_after` must be a quoted size such as \"5 MiB\"")
        })?;
    let (number, unit) = quoted
        .trim()
        .split_once(' ')
        .ok_or_else(|| format!("line {line_no}: `rotate_after` must include `MiB`"))?;
    if unit.trim() != "MiB" {
        return Err(format!("line {line_no}: `rotate_after` unit must be `MiB`"));
    }
    number
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("line {line_no}: `rotate_after` must be a whole number of MiB"))
}

fn parse_keep_copies(value: &str, line_no: usize) -> Result<u32, String> {
    value
        .parse::<u32>()
        .map_err(|_| format!("line {line_no}: `keep_copies` must be a non-negative integer"))
}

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

    /// First backup path used by the default one-copy policy.
    #[must_use]
    pub const fn backup(self) -> &'static str {
        match self {
            Self::Messages => "/var/log/messages.1",
            Self::Auth => "/var/log/auth.log.1",
        }
    }

    /// Numbered backup path (`.1` is the newest old copy).
    #[must_use]
    pub fn backup_index(self, index: u32) -> String {
        format!("{}.{index}", self.path())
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
pub const fn rotation_needed(current: u64, incoming: usize, max_bytes: u64) -> bool {
    current != 0 && current.saturating_add(incoming as u64) > max_bytes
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
        assert!(!rotation_needed(0, MAX_LOG_BYTES as usize, MAX_LOG_BYTES));
        assert!(!rotation_needed(MAX_LOG_BYTES - 10, 5, MAX_LOG_BYTES));
        assert!(rotation_needed(MAX_LOG_BYTES - 4, 5, MAX_LOG_BYTES));
        let custom = RotationConfig::new(5, 3).expect("custom policy");
        assert_eq!(custom.max_bytes(), 5 * 1024 * 1024);
        assert_eq!(custom.total_limit_bytes(), 40 * 1024 * 1024);
        assert!(!rotation_needed(
            5 * 1024 * 1024 - 10,
            5,
            custom.max_bytes()
        ));
        assert!(rotation_needed(5 * 1024 * 1024 - 4, 5, custom.max_bytes()));
    }

    #[test]
    fn rotation_config_round_trips_and_rejects_unsafe_values() {
        let config = RotationConfig::new(5, 3).expect("config");
        let rendered = config.render();
        assert!(rendered.contains("[syslogd]"));
        assert!(rendered.contains("rotate_after = \"5 MiB\""));
        assert!(rendered.contains("keep_copies = 3"));
        assert_eq!(RotationConfig::parse(&rendered).expect("parsed"), config);
        assert_eq!(
            RotationConfig::parse("# defaults are fine\n").expect("defaults"),
            RotationConfig::default()
        );
        assert!(RotationConfig::new(0, 1).is_err());
        assert!(RotationConfig::new(101, 1).is_err());
        assert!(RotationConfig::new(1, 0).is_err());
        assert!(RotationConfig::new(1, 11).is_err());
        assert!(RotationConfig::new(100, 10).is_err());
        assert!(RotationConfig::parse("[syslogd]\nrotate_after = \"5 GiB\"\n").is_err());
        assert!(RotationConfig::parse("[syslogd]\nunknown = 1\n").is_err());
        assert_eq!(Destination::Messages.backup_index(3), "/var/log/messages.3");
        assert_eq!(Destination::Auth.backup(), "/var/log/auth.log.1");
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
