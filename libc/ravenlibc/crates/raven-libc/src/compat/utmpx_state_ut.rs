// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Soundness tests for the process-wide `utmp`/`utmpx` backend state.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

static LIVE_GUARDS: AtomicUsize = AtomicUsize::new(0);

#[test]
fn utmp_state_has_no_aliased_mutable_global() {
    let source = include_str!("utmpx_state.rs");
    assert!(
        !source.contains("static mut UTMP_DB"),
        "the utmp backend must not live in a mutable static"
    );
    assert!(
        !source.contains("db<'a>()"),
        "the utmp backend must not hand out an unbounded mutable borrow"
    );
    assert!(
        source.contains("UTMP_LOCK"),
        "the utmp backend must be serialised by the process-wide lock"
    );

    let threads: std::vec::Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                for _ in 0..2_000 {
                    let guard = unsafe { db() };
                    let live = LIVE_GUARDS.fetch_add(1, Ordering::SeqCst) + 1;
                    assert_eq!(live, 1, "two utmp backend guards were live at once");
                    assert_eq!(
                        guard.legacy.path.as_slice(),
                        raven_libc_compat::utmpx::PATH_UTMP
                    );
                    std::thread::yield_now();
                    LIVE_GUARDS.fetch_sub(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
}
