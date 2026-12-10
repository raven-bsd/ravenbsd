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

use super::*;
use raven_libc_abi::errno::EINVAL;
use raven_libc_abi::signal::{SIGALRM, SIGEV_NONE, SIGEV_SIGNAL, SIGEV_THREAD, SIGEV_THREAD_ID, SIGUSR1};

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
    assert_eq!(notify_from(&event(SIGEV_THREAD, SIGUSR1, 0)), Err(invalid()));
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
