// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use raven_timemath::ClockState;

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
    let discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    let (action, next) = discipline.plan(target, 200_000_000, 10 * NS, 0, 0);
    assert_eq!(action, Action::Step { target });
    let (action, _) = next.plan(target, -1_000_000, 20 * NS, 0, 0);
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
fn frequency_uses_the_complete_observation_interval() {
    let discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    let (action, next) = discipline.plan(target, 100_000_000, 100 * NS, 0, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 100_000_000,
            frequency_ppb: 0
        }
    );
    // 100 ms slew finished at t=300 s; 100 ppm drift over 600 s leaves 60 ms.
    let (action, _) = next.plan(target, 60_000_000, 700 * NS, 0, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 60_000_000,
            frequency_ppb: 100_000
        }
    );
}

#[test]
fn frequency_accounts_for_a_partially_applied_slew() {
    let discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    let (_, next) = discipline.plan(target, 100_000_000, 0, 0, 0);
    // Half of the 100 ms correction remains pending; 100 ppm drift over
    // 600 s plus the 50 ms already applied leaves 110 ms of error.
    let (action, _) = next.plan(target, 110_000_000, 600 * NS, 50_000_000, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 110_000_000,
            frequency_ppb: 100_000
        }
    );
}

#[test]
fn discipline_clamps_learned_frequency() {
    let discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    let (action, next) = discipline.plan(target, 10_000_000, 0, 0, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 10_000_000,
            frequency_ppb: 0
        }
    );
    let (action, _) = next.plan(target, 100_000_000, 100 * NS, 0, 0);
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
    let discipline = Discipline::new();
    let target = Timespec {
        tv_sec: 1_800_000_000,
        tv_nsec: 0,
    };
    let (action, next) = discipline.plan(target, 1_000_000, 100 * NS, 0, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 1_000_000,
            frequency_ppb: 0
        }
    );
    let (action, _) = next.plan(target, 99_999, 800 * NS, 0, 0);
    assert_eq!(
        action,
        Action::Slew {
            offset_ns: 99_999,
            frequency_ppb: 0
        }
    );
}

const TEST_BASE_NS: i128 = 1_800_000_000 * NS as i128;
const TEST_INTERVAL_NS: u64 = 600 * NS;

fn timespec_from_ns(ns: i128) -> Timespec {
    let ns = u64::try_from(ns).expect("test timestamp fits");
    Timespec {
        tv_sec: (ns / NS) as i64,
        tv_nsec: (ns % NS) as i64,
    }
}

fn true_time_ns(monotonic_ns: u64, drift_ppb: i64) -> i128 {
    let monotonic = i128::from(monotonic_ns);
    TEST_BASE_NS + monotonic + monotonic * i128::from(drift_ppb) / i128::from(NS)
}

fn simulate_discipline(drift_ppb: i64, initial_error_ns: i64, cycles: usize) -> (i64, i64) {
    let mut discipline = Discipline::new();
    let mut clock = ClockState::new();
    let local_start =
        u64::try_from(TEST_BASE_NS - i128::from(initial_error_ns)).expect("local start fits");
    clock.set(local_start, 0);
    let mut last_frequency = 0;
    for cycle in 0..cycles {
        let now_ns = u64::try_from(cycle).expect("cycle fits") * TEST_INTERVAL_NS;
        let true_ns = true_time_ns(now_ns, drift_ppb);
        let local_ns = clock.position(now_ns).0;
        let offset_ns = i64::try_from(true_ns - local_ns).expect("offset fits");
        let (old_offset_ns, old_frequency_ppb) = clock.query(now_ns);
        let (action, next) = discipline.plan(
            timespec_from_ns(true_ns),
            offset_ns,
            now_ns,
            old_offset_ns,
            old_frequency_ppb,
        );
        match action {
            Action::Step { .. } => clock.set(u64::try_from(true_ns).expect("target fits"), now_ns),
            Action::Slew {
                offset_ns,
                frequency_ppb,
            } => {
                last_frequency = frequency_ppb;
                clock
                    .adjust(now_ns, Some(offset_ns), Some(frequency_ppb))
                    .expect("valid adjustment");
            }
        }
        discipline = next;
    }
    let final_ns = u64::try_from(cycles).expect("cycles fit") * TEST_INTERVAL_NS;
    let residual = true_time_ns(final_ns, drift_ppb) - clock.position(final_ns).0;
    (
        last_frequency,
        i64::try_from(residual).expect("residual fits"),
    )
}

#[test]
fn discipline_converges_over_multiple_cycles_for_both_signs() {
    for drift_ppb in [100_000_i64, -100_000, 37_500, -37_500] {
        let (frequency_ppb, residual_ns) = simulate_discipline(drift_ppb, 10_000_000_000, 8);
        assert!(
            (frequency_ppb - drift_ppb).abs() <= 1,
            "drift {drift_ppb} estimated {frequency_ppb}"
        );
        assert!(
            residual_ns.abs() <= 1_000,
            "drift {drift_ppb} residual {residual_ns} ns"
        );
    }
}

#[test]
fn discipline_converges_from_the_review_residual_case() {
    // Previous correction 100 ms, slew 200 s, interval 600 s, drift 100 ppm.
    let (frequency_ppb, residual_ns) = simulate_discipline(100_000, 100_000_000, 6);
    assert!(
        (frequency_ppb - 100_000).abs() <= 1,
        "frequency {frequency_ppb}"
    );
    assert!(residual_ns.abs() <= 1_000, "residual {residual_ns} ns");
}
