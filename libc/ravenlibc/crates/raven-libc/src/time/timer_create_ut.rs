// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `timer_create` notification-decode tests.
//!
//! LC-15: a NULL `sigevent` is the POSIX default (`SIGEV_SIGNAL` with `SIGALRM` and an empty
//! `sigev_value`), an explicit `SIGEV_SIGNAL` keeps its signal and value, `SIGEV_NONE` stays
//! valid, and a mode the libc cannot deliver is still `EINVAL`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::*;
use raven_libc_abi::errno::EINVAL;
use raven_libc_abi::signal::{
    SIGALRM, SIGEV_NONE, SIGEV_SIGNAL, SIGEV_THREAD, SIGEV_THREAD_ID, SIGUSR1,
};
use raven_libc_time::timer::Action;
use raven_libc_time::timer::{ITimerSpec, Notify};

fn event(notify: i32, signo: i32, value: u64) -> Sigevent {
    // `sigev_value`, then `sigev_signo` and `sigev_notify` in the next word.
    let word = u64::from(signo as u32) | (u64::from(notify as u32) << 32);
    Sigevent {
        bytes: [value, word, 0, 0, 0, 0, 0, 0],
    }
}

fn invalid() -> Errno {
    Errno::from_generated(EINVAL)
}

#[test]
fn timer_create_null_sigevent_defaults_to_sigalrm() {
    assert_eq!(
        notify_from(core::ptr::null()),
        Ok(Notify::Signal {
            signo: SIGALRM,
            value: 0
        })
    );
}

#[test]
fn timer_create_sigev_none_stays_valid() {
    assert_eq!(notify_from(&event(SIGEV_NONE, 0, 0)), Ok(Notify::None));
}

#[test]
fn timer_create_explicit_signal_carries_signo_and_value() {
    assert_eq!(
        notify_from(&event(SIGEV_SIGNAL, SIGUSR1, 0x1234_5678)),
        Ok(Notify::Signal {
            signo: SIGUSR1,
            value: 0x1234_5678
        })
    );
}

#[test]
fn timer_create_rejects_undeliverable_modes() {
    assert_eq!(
        notify_from(&event(SIGEV_THREAD, SIGUSR1, 0)),
        Err(invalid())
    );
    assert_eq!(
        notify_from(&event(SIGEV_THREAD_ID, SIGUSR1, 0)),
        Err(invalid())
    );
    assert_eq!(notify_from(&event(9, SIGUSR1, 0)), Err(invalid()));
}

#[test]
fn timer_create_rejects_an_out_of_range_signal() {
    assert_eq!(notify_from(&event(SIGEV_SIGNAL, 0, 0)), Err(invalid()));
    assert_eq!(notify_from(&event(SIGEV_SIGNAL, 65, 0)), Err(invalid()));
}

/// A backend that records the expiry registration and the arm.
#[derive(Default)]
struct Recording {
    watched: AtomicBool,
    unwatched: AtomicBool,
    cookie: AtomicU64,
}

impl Backend for Recording {
    fn create(&self, _clock: ClockId) -> Result<Handle, Errno> {
        Ok(Handle(1))
    }

    fn set(&self, _handle: Handle, _initial_ns: u64, _interval_ns: u64) -> Result<(), Errno> {
        Ok(())
    }

    fn close(&self, _handle: Handle) -> Result<(), Errno> {
        Ok(())
    }

    fn watch(&self, _handle: Handle, cookie: u64) -> Result<(), Errno> {
        self.cookie.store(cookie, Ordering::SeqCst);
        self.watched.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn unwatch(&self, _handle: Handle) {
        self.unwatched.store(true, Ordering::SeqCst);
    }

    fn now(&self, _clock: ClockId) -> Result<Now, Errno> {
        Ok(Now {
            clock: Timespec::ZERO,
            mono_ns: 0,
        })
    }
}

fn no_yield() {}

fn one_shot(seconds: i64) -> ITimerSpec {
    ITimerSpec {
        interval: Timespec::ZERO,
        value: Timespec {
            tv_sec: seconds,
            tv_nsec: 0,
        },
    }
}

#[test]
fn timer_create_signal_timer_delivers_the_configured_signal() {
    let registry = Registry::new(no_yield);
    let backend = Recording::default();
    let id = registry
        .create(
            &backend,
            CLOCK_REALTIME,
            Notify::Signal {
                signo: SIGUSR1,
                value: 7,
            },
        )
        .expect("create");
    assert!(
        backend.watched.load(Ordering::SeqCst),
        "signal timer is watched"
    );
    assert_eq!(backend.cookie.load(Ordering::SeqCst), id);
    registry
        .settime(&backend, id, false, one_shot(1))
        .expect("arm");
    assert_eq!(
        registry.on_event(id, 1_000_000_000),
        Some(Action::Signal {
            signo: SIGUSR1,
            value: 7
        })
    );
    registry.delete(&backend, id).expect("delete");
    assert!(
        backend.unwatched.load(Ordering::SeqCst),
        "delete unregisters"
    );
}

#[test]
fn timer_create_none_timer_needs_no_delivery_registration() {
    let registry = Registry::new(no_yield);
    let backend = Recording::default();
    let id = registry
        .create(&backend, CLOCK_REALTIME, Notify::None)
        .expect("create");
    assert!(
        !backend.watched.load(Ordering::SeqCst),
        "none timer is not watched"
    );
    registry
        .settime(&backend, id, false, one_shot(1))
        .expect("arm");
    assert_eq!(registry.on_event(id, 1_000_000_000), Some(Action::Nothing));
}
