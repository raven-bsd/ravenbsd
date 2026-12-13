// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::WriterGate;
use std::sync::Barrier;

#[test]
fn prepared_old_work_cannot_enter_the_next_capture() {
    let gate = WriterGate::<1>::new();
    assert!(gate.open(1));
    let prepared = gate.token();
    gate.close();
    assert!(gate.quiescent());
    assert!(gate.open(2));
    let old_writer = gate.admit(0, prepared);
    assert!(
        old_writer.is_none(),
        "old-generation work was admitted into the second capture"
    );
    drop(old_writer);
    assert!(gate.admit(0, 2).is_some());
}

#[test]
fn stale_token_cannot_enter_reset_or_replacement_generation() {
    let gate = WriterGate::<2>::new();
    assert_eq!(gate.token(), 0);
    assert!(gate.open(1));
    let stale = gate.token();
    gate.close();
    assert!(gate.quiescent());
    assert!(gate.admit(0, stale).is_none());
    assert!(gate.open(2));
    assert!(gate.admit(0, stale).is_none());
    let writer = gate.admit(0, 2).unwrap();
    assert!(!gate.quiescent());
    assert!(gate.admit(0, 2).is_none());
    drop(writer);
    gate.close();
    assert!(!gate.open(1));
    assert!(!gate.open(0));
}

#[test]
fn close_waits_for_an_already_admitted_other_cpu() {
    let gate = WriterGate::<2>::new();
    let admitted = Barrier::new(2);
    let release = Barrier::new(2);
    assert!(gate.open(1));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _writer = gate.admit(1, 1).unwrap();
            admitted.wait();
            release.wait();
        });
        admitted.wait();
        gate.close();
        assert!(!gate.quiescent());
        assert!(!gate.open(2));
        release.wait();
    });
    assert!(gate.quiescent());
    assert!(gate.open(2));
    assert!(gate.admit(2, 2).is_none());
}
