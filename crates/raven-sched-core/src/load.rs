// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fixed-point runnable-thread averages.

/// FreeBSD `kern_synch.c::loadav`: 5-second samples and 1-, 5- and 15-minute decay.
#[derive(Clone, Copy, Default)]
pub struct LoadAverage([u64; 3]);

impl LoadAverage {
    /// An empty load history.
    pub const fn new() -> Self {
        Self([0; 3])
    }

    /// Fold in one five-second sample of running and runnable non-idle threads.
    pub fn sample(&mut self, runnable: usize) {
        const SCALE: u64 = 1 << 16;
        // exp(-5/60), exp(-5/300), exp(-5/900), rounded to fixed point.
        const DECAY: [u64; 3] = [60_296, 64_453, 65_173];
        let current = runnable.min(crate::MAX_THREADS) as u64 * SCALE;
        for (history, decay) in self.0.iter_mut().zip(DECAY) {
            *history = (*history * decay + current * (SCALE - decay)) / SCALE;
        }
    }

    /// Load averages rounded to display hundredths.
    pub fn hundredths(self) -> [u64; 3] {
        self.0.map(|value| (value * 100 + (1 << 15)) >> 16)
    }
}
