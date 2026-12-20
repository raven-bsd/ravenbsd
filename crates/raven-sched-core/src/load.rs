// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fixed-point runnable-thread averages.

const SCALE: u64 = 1 << 16;

/// Integral of one CPU's running and queued population since the last fold.
/// A transition closes the preceding interval; a fold also closes the tail
/// when a CPU has been continuously busy or idle for a whole window.
#[derive(Default)]
pub struct RunnableWindow {
    start: u64,
    last: u64,
    count: u64,
    thread_ns: u128,
}

impl RunnableWindow {
    /// Begin at boot with only the idle thread.
    pub const fn new() -> Self {
        Self {
            start: 0,
            last: 0,
            count: 0,
            thread_ns: 0,
        }
    }

    fn advance(&mut self, now: u64) {
        let delta = now.saturating_sub(self.last);
        self.thread_ns += u128::from(delta) * u128::from(self.count);
        self.last = self.last.max(now);
    }

    /// Publish the new population at a queue transition.
    pub fn change(&mut self, now: u64, count: usize) {
        self.advance(now);
        self.count = count.min(crate::MAX_THREADS) as u64;
    }

    /// Take the mean in Q16 threads and begin the next window.
    pub fn fold(&mut self, now: u64) -> u64 {
        self.advance(now);
        let elapsed = self.last - self.start;
        if elapsed == 0 {
            return self.count * SCALE;
        }
        let mean = self.thread_ns * u128::from(SCALE) / u128::from(elapsed);
        self.thread_ns = 0;
        self.start = self.last;
        // The population never exceeds MAX_THREADS, so its Q16 mean fits.
        mean as u64
    }
}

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
        self.sample_fixed(runnable.min(crate::MAX_THREADS) as u64 * SCALE);
    }

    /// Fold the five-second mean in Q16 threads, retaining partial occupancy.
    pub fn sample_fixed(&mut self, runnable_q16: u64) {
        // exp(-5/60), exp(-5/300), exp(-5/900), rounded to fixed point.
        const DECAY: [u64; 3] = [60_296, 64_453, 65_173];
        let current = runnable_q16.min(crate::MAX_THREADS as u64 * SCALE);
        for (history, decay) in self.0.iter_mut().zip(DECAY) {
            *history = (*history * decay + current * (SCALE - decay)) / SCALE;
        }
    }

    /// Load averages rounded to display hundredths.
    pub fn hundredths(self) -> [u64; 3] {
        self.0.map(|value| (value * 100 + (1 << 15)) >> 16)
    }
}
