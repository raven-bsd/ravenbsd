// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Replay the scheduler's actual timer and population hooks with a deterministic clock.

const MAX_CPUS: usize = 4;
const MS: u64 = 1_000_000;

mod arch {
    pub mod x86_64 {
        pub mod timer {
            pub const HZ: u32 = 1000;
        }
    }
    #[cfg(target_arch = "aarch64")]
    pub use x86_64 as aarch64;
}

mod smp {
    pub fn online_cpus() -> usize {
        3
    }
}

mod time {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(0);
    pub fn set(now: u64) {
        NOW.store(now, Ordering::Relaxed);
    }
    pub fn now_ns() -> u64 {
        NOW.load(Ordering::Relaxed)
    }
}

mod sync {
    pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self {
            Self(std::sync::Mutex::new(value))
        }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
    }
}

#[path = "../../../kernel/src/sched/observe.rs"]
mod kernel;

fn transition(cpu: usize, ns: u64, runnable: usize) {
    time::set(ns);
    kernel::transition(cpu, runnable);
}

fn timer(cpu: usize, ns: u64, running: bool) {
    time::set(ns);
    kernel::tick(cpu, ns, running, !running);
}

#[test]
fn runnable_phase_sweep() {
    // A worker wakes just before the 1 kHz tick's post-wake sample,
    // runs for 100 us, then sleeps for the rest of each 50 ms period.
    // Repeat for a minute; no sample may admit a sleeping thread.
    for ms in 1..=60_000 {
        let now = ms * MS;
        let wake = ms % 50 == 1;
        if wake {
            transition(0, now, 1);
        }
        timer(0, now, false);
        if wake {
            transition(0, now + 100_000, 0);
        }
    }
    let phase = kernel::load();
    assert_eq!(kernel::read(0).unwrap().idle_ns, 60_000 * MS);
    assert!(kernel::read(3).is_none());
    // Leave CPU0 with the old sampled count and transfer its only
    // worker to CPU1, which has not yet taken a sample.
    let time = 60_001 * MS;
    transition(0, time, 1);
    timer(0, time, true);
    transition(0, time + 1, 0);
    transition(1, time + 1, 1);
    timer(1, time + 2, true);
    assert_eq!((phase, kernel::runnable()), ([0, 0, 0], 1));
    transition(3, time + 3, 10); // offline
    assert_eq!(kernel::runnable(), 1);
    timer(0, 65_000 * MS, false);
    assert_eq!(kernel::load(), [8, 2, 1]);
    // Four running/queued workers, no local ticks on their CPU.
    transition(1, 65_000 * MS, 4);
    for window in 1..=12 {
        timer(0, (65_000 + window * 5000) * MS, false);
    }
    assert_eq!(kernel::runnable(), 4);
    assert_eq!(kernel::load(), [256, 74, 26]);
    transition(1, 125_000 * MS, 0);
    for window in 1..=12 {
        timer(0, (125_000 + window * 5000) * MS, false);
    }
    assert_eq!(kernel::runnable(), 0);
    assert_eq!(kernel::load(), [94, 60, 25]);
}
