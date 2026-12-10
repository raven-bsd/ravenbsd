// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `arc4random_buf` strong-entropy gate and `arc4random` seam tests.
//!
//! The fatal `no_entropy` exit is in `raven-libc-rand`; these tests prove the shell only
//! reports a strong fill when the platform read succeeded **and** the source is not weak, and
//! that the 32-bit draw is the audited `random_u32` port with the same fatal entropy path.

use core::sync::atomic::Ordering;
use core::time::Duration;
use std::sync::mpsc;

use raven_libc_malloc::Entropy;
use raven_libc_rand::{Arc4Random, RandPlatform};

use super::{
    GATE, GATE_REGISTERED, GATE_REGISTERING, GATE_STATE, next_u32, register_gate,
    settle_gate_after_fork, strong_entropy, uniform_from,
};

/// A deterministic entropy source: the audit fixture, not a production path.
struct ScriptedEntropy(u8);

impl Entropy for ScriptedEntropy {
    fn fill(&self, buffer: &mut [u8]) -> bool {
        for (index, byte) in buffer.iter_mut().enumerate() {
            *byte = self.0.wrapping_add(index as u8);
        }
        true
    }
}

/// The platform fatal path, observed by `catch_unwind` instead of terminating the test binary.
struct FatalPlatform;

impl RandPlatform for FatalPlatform {
    fn no_entropy(&self) -> ! {
        panic!("arc4random: no entropy")
    }
}

#[test]
fn a_successful_strong_read_is_accepted() {
    assert!(strong_entropy(true, false));
}

#[test]
fn a_weak_source_is_rejected_even_when_the_read_succeeded() {
    assert!(!strong_entropy(true, true));
}

#[test]
fn a_failed_read_is_rejected() {
    assert!(!strong_entropy(false, false));
    assert!(!strong_entropy(false, true));
}

#[test]
fn the_no_weak_fallback_rule_is_a_conjunction() {
    for read_ok in [false, true] {
        for weak in [false, true] {
            assert_eq!(strong_entropy(read_ok, weak), read_ok && !weak);
        }
    }
}

#[test]
fn uniform_below_two_returns_zero_without_a_draw() {
    let mut calls = 0u32;
    let mut next = || {
        calls += 1;
        7
    };
    assert_eq!(uniform_from(0, &mut next), 0);
    assert_eq!(uniform_from(1, &mut next), 0);
    assert_eq!(calls, 0);
}

#[test]
fn uniform_two_accepts_both_values() {
    let mut script = [0u32, 1].into_iter();
    let mut next = || script.next().unwrap_or(0);
    assert_eq!(uniform_from(2, &mut next), 0);
    assert_eq!(uniform_from(2, &mut next), 1);
}

#[test]
fn uniform_power_of_two_accepts_its_full_range() {
    let mut script = [0u32, 3].into_iter();
    let mut next = || script.next().unwrap_or(0);
    assert_eq!(uniform_from(4, &mut next), 0);
    assert_eq!(uniform_from(4, &mut next), 3);
}

#[test]
fn uniform_rejects_values_below_the_modulo_boundary() {
    let mut calls = 0u32;
    let mut script = [0u32, 4].into_iter();
    let mut next = || {
        calls += 1;
        script.next().unwrap_or(4)
    };
    assert_eq!(uniform_from(62, &mut next), 4);
    assert_eq!(calls, 2);
}

#[test]
fn uniform_full_range_rejects_zero() {
    let mut calls = 0u32;
    let mut script = [0u32, 1].into_iter();
    let mut next = || {
        calls += 1;
        script.next().unwrap_or(1)
    };
    assert_eq!(uniform_from(u32::MAX, &mut next), 1);
    assert_eq!(calls, 2);
}

/// An entropy source that fails every fill.
struct FailedEntropy;

impl Entropy for FailedEntropy {
    fn fill(&self, _buffer: &mut [u8]) -> bool {
        false
    }
}

#[test]
fn the_arc4random_seam_is_the_audited_random_u32_port() {
    let entropy = ScriptedEntropy(0x5a);
    let platform = FatalPlatform;
    let mut exported = Arc4Random::new();
    let mut direct = exported.clone();

    let first = next_u32(&mut exported, &entropy, &platform);
    assert_eq!(first, direct.random_u32(&entropy, &platform));

    let second = next_u32(&mut exported, &entropy, &platform);
    assert_eq!(second, direct.random_u32(&entropy, &platform));
    assert_ne!(first, second);
}

#[test]
fn a_failed_entropy_fill_takes_the_fatal_no_entropy_path() {
    let mut state = Arc4Random::new();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        next_u32(&mut state, &FailedEntropy, &FatalPlatform)
    }));

    let payload = outcome.expect_err("no_entropy must not return");
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or_default();
    assert!(message.contains("arc4random: no entropy"));
}

/// S888-R01: a fork snapshot can carry `GATE_REGISTERING` from a thread that does not exist in
/// the child. The child repair must settle the registration itself and clear the inherited lock
/// word; the next gate acquisition then returns instead of spinning before the child can reseed.
#[test]
fn child_gate_repair_releases_an_inherited_registering_state() {
    GATE.store(0x1234, Ordering::Release);
    GATE_STATE.store(GATE_REGISTERING, Ordering::Release);

    settle_gate_after_fork();

    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        register_gate();
        let _ = sender.send(());
    });
    let progressed = receiver.recv_timeout(Duration::from_secs(2)).is_ok();
    if !progressed {
        // Release the worker instead of leaving a spinner in the test binary; the assertion
        // below still reports the child repair defect.
        GATE_STATE.store(GATE_REGISTERED, Ordering::Release);
    }
    worker.join().expect("gate worker");

    assert!(
        progressed,
        "the child gate waited for a registration owner that does not exist in the child"
    );
    assert_eq!(GATE.load(Ordering::Acquire), 0, "inherited lock word");
    assert_eq!(
        GATE_STATE.load(Ordering::Acquire),
        GATE_REGISTERED,
        "registration byte"
    );
}
