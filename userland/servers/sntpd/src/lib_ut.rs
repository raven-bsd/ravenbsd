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

#[test]
fn measurement_reports_stratum_and_network_delay() {
    let measurement = measure(&reply(1_798_000_000), ORIGIN, 750_000_000).unwrap();
    assert_eq!(measurement.stratum, 2);
    assert_eq!(measurement.delay_ns, 500_000_000);
    assert_eq!(measurement.time.tv_nsec, 500_000_000);
}

#[test]
fn time_helpers_keep_offsets_and_advance_across_seconds() {
    let local = Timespec {
        tv_sec: 1_798_000_000,
        tv_nsec: 500_000_000,
    };
    assert_eq!(
        offset_ns(
            Timespec {
                tv_sec: 1_798_000_001,
                tv_nsec: 250_000_000,
            },
            local
        ),
        Some(750_000_000)
    );
    assert_eq!(
        add_ns(local, 500_000_000),
        Some(Timespec {
            tv_sec: 1_798_000_001,
            tv_nsec: 0
        })
    );
    assert!(
        offset_ns(
            local,
            Timespec {
                tv_sec: -1,
                tv_nsec: 0
            }
        )
        .is_none()
    );
}

#[test]
fn discipline_steps_large_offsets_and_slews_small_ones() {
    let mut discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    assert_eq!(
        discipline.plan(target, 200_000_000, 10 * NS, 0, 0),
        Action::Step { target }
    );
    let action = discipline.plan(target, -1_000_000, 10 * NS, 0, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: -1_000_000,
            frequency_ppb: 0
        }
    );
    assert_eq!(slew_duration_ns(-1_000_000), 2_000_000_000);
}

#[test]
fn discipline_learns_frequency_after_the_previous_slew_finishes() {
    let mut discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    assert_eq!(
        discipline.plan(target, 1_000_000, 100 * NS, 0, 0),
        Action::Slew {
            offset_ns: 1_000_000,
            frequency_ppb: 0
        }
    );
    let action = discipline.plan(target, 60_000_000, 700 * NS, 0, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 60_000_000,
            frequency_ppb: 100_334
        }
    );
    // A sample while the previous slew is still pending must not revise frequency.
    let action = discipline.plan(target, 10_000_000, 701 * NS, 1, 100_334);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 10_000_000,
            frequency_ppb: 100_334
        }
    );
}

#[test]
fn discipline_clamps_learned_frequency() {
    let mut discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    assert_eq!(
        discipline.plan(target, 10_000_000, 0, 0, 0),
        Action::Slew {
            offset_ns: 10_000_000,
            frequency_ppb: 0
        }
    );
    let action = discipline.plan(target, 100_000_000, 100 * NS, 0, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 100_000_000,
            frequency_ppb: MAX_TRACKED_FREQUENCY_PPB
        }
    );
}

#[test]
fn discipline_ignores_small_residuals_for_frequency() {
    let mut discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    assert_eq!(
        discipline.plan(target, 1_000_000, 100 * NS, 0, 0),
        Action::Slew {
            offset_ns: 1_000_000,
            frequency_ppb: 0
        }
    );
    assert_eq!(
        discipline.plan(target, 99_999, 800 * NS, 0, 0),
        Action::Slew {
            offset_ns: 99_999,
            frequency_ppb: 0
        }
    );
}
