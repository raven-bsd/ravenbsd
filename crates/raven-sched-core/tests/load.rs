// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Regression coverage for the BSD fixed-point load averages.

use raven_sched_core::load::{LoadAverage, RunnableWindow};

#[test]
fn weighted_count_is_independent_of_phase_and_tick_delay() {
    for period in [1, 10, 50, 100, 250, 500] {
        let period = period * 1_000_000;
        for offset in [0, period / 2, period - 100_000] {
            let mut window = RunnableWindow::new();
            for start in (0..5_000_000_000).step_by(period as usize) {
                window.change(start + offset, 1);
                window.change(start + offset + 100_000, 0);
            }
            assert_eq!(window.fold(5_000_000_000), 100_000 * 65_536 / period);
        }
    }
    let mut window = RunnableWindow::new();
    window.change(0, 9);
    window.change(u64::MAX / 2, 0);
    assert_eq!(window.fold(u64::MAX - 1), 9 * 32_768);
}

#[test]
fn decay_preserves_zero_one_four_and_backlog() {
    // Golden hundredths after 5 s, 1, 5 and 15 minutes under load,
    // then one idle sample. Includes truncation at every Q16 fold.
    for (runnable, expected) in [
        (0, [[0; 3]; 5]),
        (
            1,
            [
                [8, 2, 1],
                [63, 18, 6],
                [99, 63, 28],
                [100, 95, 63],
                [92, 93, 63],
            ],
        ),
        (
            4,
            [
                [32, 7, 2],
                [253, 72, 26],
                [397, 253, 113],
                [400, 380, 253],
                [368, 374, 251],
            ],
        ),
        (
            9,
            [
                [72, 15, 5],
                [569, 163, 58],
                [894, 569, 255],
                [900, 855, 569],
                [828, 841, 566],
            ],
        ),
    ] {
        let mut load = LoadAverage::new();
        for (samples, vector) in [1, 11, 48, 120].into_iter().zip(expected) {
            for _ in 0..samples {
                load.sample(runnable);
            }
            assert_eq!(load.hundredths(), vector, "runnable={runnable}");
        }
        load.sample(0);
        assert_eq!(load.hundredths(), expected[4], "idle after {runnable}");
    }
}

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
