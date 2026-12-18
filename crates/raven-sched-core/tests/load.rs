// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Regression coverage for the BSD fixed-point load averages.

use raven_sched_core::load::LoadAverage;

#[test]
fn four_runnable_threads_follow_the_three_freebsd_decay_windows() {
    let mut load = LoadAverage::default();
    assert_eq!(load.hundredths(), [0, 0, 0]);
    for _ in 0..12 {
        load.sample(4);
    }
    let [one, five, fifteen] = load.hundredths();
    assert!((250..=255).contains(&one));
    assert!((70..=75).contains(&five));
    assert!((24..=29).contains(&fifteen));
    for _ in 0..12 {
        load.sample(0);
    }
    let [one, five, fifteen] = load.hundredths();
    assert!((91..=95).contains(&one));
    assert!((57..=61).contains(&five));
    assert!((22..=27).contains(&fifteen));
}
