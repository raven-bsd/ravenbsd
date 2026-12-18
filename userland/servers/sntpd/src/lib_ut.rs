// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

const ORIGIN: [u8; 8] = *b"testtime";

fn reply(unix: u64) -> [u8; HEADER_LEN] {
    let mut packet = request(ORIGIN);
    packet[0] = (4 << 3) | 4;
    packet[1] = 2;
    packet[24..32].copy_from_slice(&ORIGIN);
    let whole = (unix + NTP_EPOCH) << 32;
    packet[32..40].copy_from_slice(&whole.to_be_bytes());
    packet[40..48].copy_from_slice(&(whole | 0x4000_0000).to_be_bytes());
    packet
}

#[test]
fn clock_from_zero_uses_the_server_time_and_correct_ntp_era() {
    for now in [1_798_000_000, 2_300_000_000] {
        let time = sample(&reply(now), ORIGIN, 750_000_000).unwrap();
        assert_eq!((time.tv_sec, time.tv_nsec), (now as i64, 500_000_000));
    }
}

#[test]
fn unusable_or_unmatched_samples_cannot_set_the_clock() {
    let good = reply(1_798_000_000);
    for (index, bad) in [(0, 0xe4), (0, 0x23), (0, 0x34), (1, 0), (1, 16), (24, 0)] {
        let mut packet = good;
        packet[index] = bad;
        assert!(sample(&packet, ORIGIN, 750_000_000).is_none());
    }
    assert!(sample(&good[..47], ORIGIN, 750_000_000).is_none());
    assert!(sample(&good, ORIGIN, 100_000_000).is_none());
    assert!(sample(&reply(0), ORIGIN, 750_000_000).is_none());
}
