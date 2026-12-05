// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Optional aarch64 boot-stage timing for the DR-72 kernel-startup budget.
//!
//! The loader banner to kernel banner window is the DR-72 kernel-startup row. Attaching an
//! exclusive cost to every kernel init step makes a regression attributable to the exact stage
//! instead of only to the end-to-end number. The timer is off by default and enabled with the
//! `boottime` command-line flag, so an ordinary release boot writes no extra serial bytes.
//!
//! The clock is the architectural physical counter (`CNTPCT_EL0`), which QEMU advances with the
//! host monotonic clock and the Pi 4 advances from its 19.2 MHz crystal. `CNTFRQ_EL0` gives the
//! frequency, so the conversion is exact for both.

use crate::arch::aarch64::timer;
use crate::kprintln;

/// Microseconds represented by `ticks` at `frequency` Hz.
pub(crate) fn ticks_to_us(ticks: u64, frequency: u64) -> u64 {
    if frequency == 0 {
        return 0;
    }
    ticks
        .checked_mul(1_000_000)
        .and_then(|scaled| scaled.checked_div(frequency))
        .unwrap_or(u64::MAX)
}

/// Exclusive boot-stage timer, created at `kmain` entry.
pub(crate) struct StageTimer {
    enabled: bool,
    frequency: u64,
    start: u64,
    last: u64,
}

impl StageTimer {
    /// Start the timer at `kmain` entry; `enabled` is the parsed `boottime` flag.
    pub(crate) fn new(enabled: bool, entry: u64) -> Self {
        Self {
            enabled,
            frequency: timer::frequency(),
            start: entry,
            last: entry,
        }
    }

    /// Print the exclusive cost since the previous mark and start the next interval.
    pub(crate) fn mark(&mut self, name: &str) {
        if !self.enabled {
            return;
        }
        let now = timer::read_counter();
        let us = ticks_to_us(now.saturating_sub(self.last), self.frequency);
        let at = ticks_to_us(now.saturating_sub(self.start), self.frequency);
        self.last = now;
        kprintln!("boot-stage: {name} {us} us at {at} us");
    }
}
