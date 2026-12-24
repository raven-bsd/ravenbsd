// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Clock, ManualClock, format_timestamp};

#[test]
fn manual_clock_and_timestamp_format() {
    let clock = ManualClock::new(0);
    assert_eq!(clock.now(), 0);
    clock.advance(30);
    clock.set(1_766_611_200);
    assert_eq!(clock.now(), 1_766_611_200);
    assert_eq!(format_timestamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_timestamp(1_766_611_200), "2025-12-24T21:20:00Z");
}
