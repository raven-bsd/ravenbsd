// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `ether_hostton(3)`: the FreeBSD `lib/libc/net/ether_addr.c` `/etc/ethers` lookup.
//!
//! The donor reads `/etc/ethers`, parses each line as six hex octets plus a host name and
//! returns 0 on a match, 1 otherwise. No address is written on a miss.

#[cfg(target_os = "none")]
use alloc::vec::Vec;
#[cfg(target_os = "none")]
use core::ffi::c_char;
#[cfg(target_os = "none")]
use core::ffi::c_int;

/// The largest `/etc/ethers` image the shell reads.
#[cfg(target_os = "none")]
const MAX_ETHERS: usize = 64 * 1024;

/// One hexadecimal digit.
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => byte.checked_sub(b'0'),
        b'a'..=b'f' => byte
            .checked_sub(b'a')
            .and_then(|value| value.checked_add(10)),
        b'A'..=b'F' => byte
            .checked_sub(b'A')
            .and_then(|value| value.checked_add(10)),
        _ => None,
    }
}

/// Skip spaces and tabs.
fn skip_space(line: &[u8], mut index: usize) -> usize {
    while let Some(byte) = line.get(index) {
        if !byte.is_ascii_whitespace() {
            break;
        }
        index = index.saturating_add(1);
    }
    index
}

/// Parse `xx:xx:xx:xx:xx:xx host` (the donor's `ether_line` without the `sscanf`).
fn parse_line(line: &[u8]) -> Option<([u8; 6], &[u8])> {
    let mut index = skip_space(line, 0);
    if line.get(index) == Some(&b'#') {
        return None;
    }
    let mut address = [0u8; 6];
    for slot_index in 0..6 {
        let start = index;
        let mut value = 0u16;
        while let Some(byte) = line.get(index) {
            let Some(digit) = hex(*byte) else {
                break;
            };
            value = value.saturating_mul(16).saturating_add(u16::from(digit));
            index = index.saturating_add(1);
        }
        if index == start {
            return None;
        }
        *address.get_mut(slot_index)? = value as u8;
        if slot_index < 5 {
            if line.get(index) != Some(&b':') {
                return None;
            }
            index = index.saturating_add(1);
        }
    }
    index = skip_space(line, index);
    let start = index;
    while let Some(byte) = line.get(index) {
        if byte.is_ascii_whitespace() {
            break;
        }
        index = index.saturating_add(1);
    }
    let hostname = line.get(start..index)?;
    if hostname.is_empty() {
        None
    } else {
        Some((address, hostname))
    }
}

/// Find `hostname` in the ethers text; copy the address only on a match.
fn lookup(data: &[u8], hostname: &[u8], out: &mut [u8; 6]) -> bool {
    for line in data.split(|byte| *byte == b'\n') {
        if let Some((address, host)) = parse_line(line) {
            if host == hostname {
                out.copy_from_slice(&address);
                return true;
            }
        }
    }
    false
}

/// Read `/etc/ethers` through the platform file seam.
#[cfg(target_os = "none")]
fn read_ethers() -> Result<Vec<u8>, raven_libc_platform::Errno> {
    let platform = crate::ffi::platform::global();
    let fd = platform.open(b"/etc/ethers", raven_libc_abi::fcntl::O_RDONLY as u32, 0)?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    while data.len() < MAX_ETHERS {
        let want = core::cmp::min(chunk.len(), MAX_ETHERS.saturating_sub(data.len()));
        let Some(slice) = chunk.get_mut(..want) else {
            break;
        };
        match platform.read(fd, slice) {
            Ok(0) => break,
            Ok(count) => {
                if let Some(bytes) = slice.get(..count) {
                    data.extend_from_slice(bytes);
                }
            }
            Err(error) => {
                let _ = platform.close(fd);
                return Err(error);
            }
        }
    }
    platform.close(fd)?;
    Ok(data)
}

/// `ether_hostton`.
///
/// # Safety
/// `hostname` is NULL or NUL terminated; `address` is NULL or six writable bytes.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ether_hostton(hostname: *const c_char, address: *mut u8) -> c_int {
    if hostname.is_null() || address.is_null() {
        return 1;
    }
    // SAFETY: the caller's NUL-terminated host name.
    let hostname = unsafe { crate::ffi::cstr::slice(hostname) };
    let data = match read_ethers() {
        Ok(data) => data,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            return 1;
        }
    };
    let mut octets = [0u8; 6];
    if lookup(&data, hostname, &mut octets) {
        // SAFETY: the caller granted six writable bytes at `address`.
        unsafe { core::ptr::copy_nonoverlapping(octets.as_ptr(), address, 6) };
        0
    } else {
        1
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
mod tests {
    use super::{lookup, parse_line};

    const SAMPLE: &[u8] = b"# /etc/ethers\n00:11:22:33:44:55 host-a\n\
0:1:2:3:4:5 host-b\n+ yp-entry\nbroken line\n";

    #[test]
    fn a_known_entry_copies_its_address() {
        let mut out = [9u8; 6];
        assert!(lookup(SAMPLE, b"host-a", &mut out));
        assert_eq!(out, [0x00, 0x11, 0x22, 0x33, 0x44, 0x55]);
    }

    #[test]
    fn a_second_known_entry_matches_too() {
        let mut out = [9u8; 6];
        assert!(lookup(SAMPLE, b"host-b", &mut out));
        assert_eq!(out, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_missing_host_is_not_found_and_keeps_the_output() {
        let mut out = [9u8; 6];
        assert!(!lookup(SAMPLE, b"missing", &mut out));
        assert_eq!(out, [9u8; 6]);
    }

    #[test]
    fn comments_and_malformed_lines_are_skipped() {
        assert_eq!(parse_line(b"# comment"), None);
        assert_eq!(parse_line(b"+ yp-entry"), None);
        assert_eq!(parse_line(b"broken line"), None);
        assert_eq!(parse_line(b"00:11:22:33:44 host"), None);
    }

    #[test]
    fn uppercase_hex_is_accepted() {
        let parsed = parse_line(b"AA:BB:CC:DD:EE:FF host\n").expect("valid line");
        assert_eq!(parsed.0, [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]);
        assert_eq!(parsed.1, b"host");
    }
}
