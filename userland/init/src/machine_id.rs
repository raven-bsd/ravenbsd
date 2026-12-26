// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Persistent `/etc/machine-id` created by `svcd` on the first boot of a writable root.
//!
//! The file follows the machine-id convention: 32 lowercase hexadecimal characters followed by
//! a newline, owned by root and read-only. `svcd` is the only writer and generates it only when
//! absent. Existing files are preserved; malformed files are reported without regeneration.

#[cfg(target_os = "none")]
use alloc::string::String;

/// Canonical machine-id path relative to the mounted persistent root.
pub const MACHINE_ID_PATH: &str = "/etc/machine-id";
/// Number of hexadecimal characters in a machine-id.
pub const MACHINE_ID_HEX_LEN: usize = 32;
/// Number of bytes in the on-disk machine-id file (hex characters plus newline).
pub const MACHINE_ID_FILE_LEN: usize = MACHINE_ID_HEX_LEN + 1;

/// Classification of an existing `/etc/machine-id` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Existing<'a> {
    /// The file has no non-whitespace content.
    Empty,
    /// The file contains a valid machine-id.
    Valid(&'a str),
    /// The file is non-empty but not a valid machine-id.
    Invalid,
}

/// State of the machine-id after an ensure operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A new ID was generated and written.
    Generated,
    /// A valid ID already existed and was left unchanged.
    Kept,
}

/// Encode 16 random bytes as a lowercase machine-id file payload.
pub fn encode(random: &[u8; 16]) -> [u8; MACHINE_ID_FILE_LEN] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; MACHINE_ID_FILE_LEN];
    for (index, byte) in random.iter().enumerate() {
        out[index * 2] = HEX[usize::from(byte >> 4)];
        out[index * 2 + 1] = HEX[usize::from(byte & 0x0f)];
    }
    out[MACHINE_ID_HEX_LEN] = b'\n';
    out
}

/// Validate and classify an existing file payload.
pub fn classify(bytes: &[u8]) -> Existing<'_> {
    let Ok(text) = core::str::from_utf8(bytes) else {
        return Existing::Invalid;
    };
    let trimmed = text.trim_matches(|character: char| character.is_ascii_whitespace());
    if trimmed.is_empty() {
        return Existing::Empty;
    }
    if trimmed.len() == MACHINE_ID_HEX_LEN && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Existing::Valid(trimmed)
    } else {
        Existing::Invalid
    }
}

/// Decide whether to generate a new ID from the observed existing payload.
///
/// Only a missing file triggers generation. An existing file is never rewritten.
pub fn should_generate(existing: Option<&[u8]>) -> bool {
    existing.is_none()
}

/// Ensure the persistent root has a machine-id. `root` is `""` after a pivot or `"/root"` when
/// the root filesystem is mounted there.
#[cfg(target_os = "none")]
pub fn ensure(root: &str) -> Result<Outcome, String> {
    use alloc::format;
    use raven_abi::errno::Errno;

    let path = format!("{root}{MACHINE_ID_PATH}");
    let outcome = match raven_rt::fs::read_to_vec(&path) {
        Ok(bytes) => match classify(&bytes) {
            Existing::Valid(_) | Existing::Empty => Outcome::Kept,
            Existing::Invalid => {
                return Err(format!(
                    "{path}: malformed machine-id; leaving the existing file unchanged"
                ));
            }
        },
        Err(Errno::ENOENT) => write_new_id(root)?,
        Err(error) => return Err(format!("{path}: {}", error.description())),
    };
    if outcome == Outcome::Generated
        && let Err(error) = raven_rt::fs::sync()
    {
        return Err(format!("sync {path}: {}", error.description()));
    }
    Ok(outcome)
}

#[cfg(target_os = "none")]
fn write_new_id(root: &str) -> Result<Outcome, String> {
    use alloc::format;
    use raven_abi::errno::Errno;
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};

    let path = format!("{root}{MACHINE_ID_PATH}");
    let mut random = [0u8; 16];
    fill_random(&mut random).map_err(|error| format!("random source: {}", error.description()))?;
    let encoded = encode(&random);
    let temporary = format!("{root}/etc/.machine-id.tmp");
    let flags = O_WRONLY | O_CREAT | O_TRUNC;
    let mut file = raven_rt::fs::open(&temporary, flags)
        .map_err(|error| format!("open {temporary}: {}", error.description()))?;
    let mut written = 0usize;
    while written < encoded.len() {
        match file.write(&encoded[written..]) {
            Ok(0) => return Err(format!("write {temporary}: short write")),
            Ok(count) => written += count,
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(format!("write {temporary}: {}", error.description())),
        }
    }
    file.close()
        .map_err(|error| format!("close {temporary}: {}", error.description()))?;
    if let Err(error) = raven_rt::fs::chmod(&temporary, 0o444) {
        let _ = raven_rt::fs::unlink(&temporary);
        return Err(format!("chmod {temporary}: {}", error.description()));
    }
    if let Err(error) = raven_rt::fs::rename(&temporary, &path) {
        let _ = raven_rt::fs::unlink(&temporary);
        return Err(format!(
            "rename {temporary} -> {path}: {}",
            error.description()
        ));
    }
    Ok(Outcome::Generated)
}

#[cfg(target_os = "none")]
fn fill_random(out: &mut [u8; 16]) -> Result<(), raven_abi::errno::Errno> {
    let mut filled = 0usize;
    let mut retries = 0usize;
    while filled < out.len() {
        match raven_rt::sys::getrandom(&mut out[filled..]) {
            Ok(0) => return Err(raven_abi::errno::Errno::EIO),
            Ok(count) => filled += count,
            Err(raven_abi::errno::Errno::EINTR) => continue,
            Err(raven_abi::errno::Errno::EAGAIN) if retries < 100 => {
                retries += 1;
                let _ = raven_rt::nanosleep(10_000_000);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "machine_id_ut.rs"]
mod tests;
