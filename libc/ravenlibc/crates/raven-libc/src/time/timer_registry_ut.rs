// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Timer registry model tests: identity, clock selection, rollback and exclusion.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use super::*;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::thread;

use raven_abi::types::Handle;
use raven_libc_abi::structs::Timespec;
use raven_libc_time::sys::ClockId;
use raven_libc_time::timer::{ITimerSpec, Notify};

/// A recording backend that can force `set` to fail and reports overlap.
struct Fake {
    next_handle: AtomicU32,
    realtime_ns: u64,
    mono_ns: u64,
    fail_set: AtomicBool,
    created: AtomicUsize,
    closed: AtomicUsize,
    last_initial: AtomicU64,
    last_interval: AtomicU64,
    inside: AtomicUsize,
    max_inside: AtomicUsize,
}

impl Fake {
    fn new(realtime_ns: u64, mono_ns: u64) -> Self {
        Self {
            next_handle: AtomicU32::new(0x100),
            realtime_ns,
            mono_ns,
            fail_set: AtomicBool::new(false),
            created: AtomicUsize::new(0),
            closed: AtomicUsize::new(0),
            last_initial: AtomicU64::new(0),
            last_interval: AtomicU64::new(0),
            inside: AtomicUsize::new(0),
            max_inside: AtomicUsize::new(0),
        }
    }

    fn enter(&self) {
        let inside = self.inside.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_inside.fetch_max(inside, Ordering::SeqCst);
    }

    fn leave(&self) {
        self.inside.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Backend for Fake {
    fn create(&self, _clock: ClockId) -> Result<Handle, Errno> {
        self.enter();
        let handle = self.next_handle.fetch_add(1, Ordering::SeqCst);
        self.created.fetch_add(1, Ordering::SeqCst);
        self.leave();
        Ok(Handle(handle))
    }

    fn set(&self, _handle: Handle, initial_ns: u64, interval_ns: u64) -> Result<(), Errno> {
        self.enter();
        // The production registry holds its exclusion across this backend call; the sleep makes
        // two overlapping callers observable if that exclusion is removed.
        thread::sleep(std::time::Duration::from_millis(1));
        self.last_initial.store(initial_ns, Ordering::SeqCst);
        self.last_interval.store(interval_ns, Ordering::SeqCst);
        let failed = self.fail_set.load(Ordering::SeqCst);
        self.leave();
        if failed {
            return Err(Errno::from_generated(raven_libc_abi::errno::EAGAIN));
        }
        Ok(())
    }

    fn close(&self, _handle: Handle) -> Result<(), Errno> {
        self.closed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn now(&self, clock: ClockId) -> Result<Now, Errno> {
        let clock_ns = match clock {
            ClockId::Realtime => self.realtime_ns,
            ClockId::Monotonic => self.mono_ns,
        };
        Ok(Now {
            clock: from_ns(clock_ns),
            mono_ns: self.mono_ns,
        })
    }
}

fn host_yield() {
    std::thread::yield_now();
}

fn new_registry() -> Registry {
    Registry::new(host_yield)
}

fn from_ns(ns: u64) -> Timespec {
    Timespec {
        tv_sec: (ns / 1_000_000_000) as i64,
        tv_nsec: (ns % 1_000_000_000) as i64,
    }
}

fn spec(seconds: i64, nanos: i64) -> ITimerSpec {
    ITimerSpec {
        interval: Timespec::ZERO,
        value: Timespec {
            tv_sec: seconds,
            tv_nsec: nanos,
        },
    }
}

#[test]
fn create_records_identity_and_clock() {
    let registry = new_registry();
    let backend = Fake::new(100_000_000_000, 5_000_000_000);
    let monotonic = registry
        .create(&backend, 4, Notify::None)
        .expect("monotonic create");
    let realtime = registry
        .create(&backend, 0, Notify::None)
        .expect("realtime create");
    assert_ne!(monotonic, realtime);
    assert_eq!(
        registry.gettime(&backend, monotonic).expect("get"),
        ITimerSpec::default()
    );
    assert_eq!(backend.created.load(Ordering::SeqCst), 2);
    registry.delete(&backend, monotonic).expect("delete one");
    registry.delete(&backend, realtime).expect("delete two");
    assert_eq!(backend.closed.load(Ordering::SeqCst), 2);
}

#[test]
fn absolute_arm_uses_the_timers_own_clock() {
    let registry = new_registry();
    let backend = Fake::new(100_000_000_000, 5_000_000_000);
    let monotonic = registry
        .create(&backend, 4, Notify::None)
        .expect("monotonic create");
    registry
        .settime(&backend, monotonic, true, spec(5, 500_000_000))
        .expect("monotonic arm");
    assert_eq!(backend.last_initial.load(Ordering::SeqCst), 500_000_000);

    let realtime = registry
        .create(&backend, 0, Notify::None)
        .expect("realtime create");
    registry
        .settime(&backend, realtime, true, spec(100, 400_000_000))
        .expect("realtime arm");
    assert_eq!(backend.last_initial.load(Ordering::SeqCst), 400_000_000);
}

#[test]
fn a_rejected_arm_leaves_the_model_disarmed() {
    let registry = new_registry();
    let backend = Fake::new(100_000_000_000, 5_000_000_000);
    let timer = registry.create(&backend, 4, Notify::None).expect("create");
    backend.fail_set.store(true, Ordering::SeqCst);
    assert_eq!(
        registry.settime(&backend, timer, false, spec(1, 0)),
        Err(Errno::from_generated(raven_libc_abi::errno::EAGAIN))
    );
    assert_eq!(
        registry.gettime(&backend, timer).expect("get"),
        ITimerSpec::default()
    );
}

#[test]
fn a_rejected_rearm_restores_the_previous_value() {
    let registry = new_registry();
    let backend = Fake::new(100_000_000_000, 5_000_000_000);
    let timer = registry.create(&backend, 4, Notify::None).expect("create");
    registry
        .settime(&backend, timer, false, spec(2, 0))
        .expect("arm");
    backend.fail_set.store(true, Ordering::SeqCst);
    assert_eq!(
        registry.settime(&backend, timer, false, spec(3, 0)),
        Err(Errno::from_generated(raven_libc_abi::errno::EAGAIN))
    );
    let current = registry.gettime(&backend, timer).expect("get");
    assert_eq!(current.value, from_ns(2_000_000_000));
}

#[test]
fn delete_invalidates_the_identity() {
    let registry = new_registry();
    let backend = Fake::new(100_000_000_000, 5_000_000_000);
    let timer = registry.create(&backend, 4, Notify::None).expect("create");
    registry.delete(&backend, timer).expect("delete");
    assert_eq!(
        registry.gettime(&backend, timer),
        Err(Errno::from_generated(EINVAL))
    );
    assert_eq!(
        registry.settime(&backend, timer, false, spec(1, 0)),
        Err(Errno::from_generated(EINVAL))
    );
    assert_eq!(
        registry.delete(&backend, timer),
        Err(Errno::from_generated(EINVAL))
    );
}

#[test]
fn parallel_operations_hold_the_exclusion() {
    let registry = new_registry();
    let backend = Fake::new(100_000_000_000, 5_000_000_000);
    let failures = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..100 {
                    let Ok(timer) = registry.create(&backend, 4, Notify::None) else {
                        failures.fetch_add(1, Ordering::SeqCst);
                        continue;
                    };
                    if registry
                        .settime(&backend, timer, false, spec(1, 0))
                        .is_err()
                    {
                        failures.fetch_add(1, Ordering::SeqCst);
                    }
                    if registry.gettime(&backend, timer).is_err() {
                        failures.fetch_add(1, Ordering::SeqCst);
                    }
                    if registry.delete(&backend, timer).is_err() {
                        failures.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
    });
    assert_eq!(failures.load(Ordering::SeqCst), 0);
    assert_eq!(backend.max_inside.load(Ordering::SeqCst), 1);
    assert_eq!(backend.created.load(Ordering::SeqCst), 800);
    assert_eq!(backend.closed.load(Ordering::SeqCst), 800);
}

#[test]
fn overrun_is_zero_until_pg19() {
    let registry = new_registry();
    let backend = Fake::new(100_000_000_000, 5_000_000_000);
    let timer = registry.create(&backend, 4, Notify::None).expect("create");
    assert_eq!(registry.getoverrun(timer), Ok(0));
    assert_eq!(
        registry.getoverrun(timer.wrapping_add(1)),
        Err(Errno::from_generated(EINVAL))
    );
}
