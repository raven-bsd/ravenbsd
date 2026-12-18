// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Request and reply calculations for a unicast SNTP client.

#![no_std]
#![forbid(unsafe_code)]

use raven_abi::types::Timespec;

/// NTP header length with no extensions or authenticator.
pub const HEADER_LEN: usize = 48;

const NTP_EPOCH: u64 = 2_208_988_800;
const UNIX_2020: u64 = 1_577_836_800;
const UNIX_2100: u64 = 4_102_444_800;
const NS: u64 = 1_000_000_000;

/// Write an NTPv4 client header with a unique request timestamp.
#[must_use]
pub fn request(origin: [u8; 8]) -> [u8; HEADER_LEN] {
    let mut packet = [0; HEADER_LEN];
    packet[0] = (4 << 3) | 3;
    packet[40..48].copy_from_slice(&origin);
    packet
}

/// Validate a unicast server reply and estimate UTC at receipt from the monotonic round trip.
///
/// The checks follow NetBSD's imported SNTP `process_pkt`. The standard four-timestamp
/// calculation yields server transmit time plus half the network delay at receipt. Using
/// elapsed monotonic time for the local interval also works before realtime is initialized.
#[must_use]
pub fn sample(packet: &[u8], origin: [u8; 8], round_trip_ns: u64) -> Option<Timespec> {
    let header = packet.get(..HEADER_LEN)?;
    let flags = header[0];
    if flags >> 6 == 3
        || !matches!((flags >> 3) & 7, 3 | 4)
        || flags & 7 != 4
        || !(1..=15).contains(&header[1])
        || header[24..32] != origin
    {
        return None;
    }
    let received = unix_ns(header[32..40].try_into().ok()?)?;
    let sent = unix_ns(header[40..48].try_into().ok()?)?;
    let server_ns = sent.checked_sub(received)?;
    let network_ns = round_trip_ns.checked_sub(server_ns)?;
    let now = sent.checked_add(network_ns / 2)?;
    Some(Timespec {
        tv_sec: (now / NS) as i64,
        tv_nsec: (now % NS) as i64,
    })
}

fn unix_ns(wire: [u8; 8]) -> Option<u64> {
    let timestamp = u64::from_be_bytes(wire);
    if timestamp == 0 {
        return None;
    }
    let seconds = (timestamp >> 32) as u32;
    // Unfold the 2036 rollover into the deployment's supported UTC window.
    let since_floor = seconds.wrapping_sub((UNIX_2020 + NTP_EPOCH) as u32);
    let unix = UNIX_2020 + u64::from(since_floor);
    (unix < UNIX_2100).then(|| unix * NS + ((u64::from(timestamp as u32) * NS) >> 32))
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
