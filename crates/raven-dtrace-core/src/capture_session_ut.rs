// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Error, Owner, Session, State, Target};

#[test]
fn owner_is_full_process_identity_and_privilege_checks_precede_generation() {
    let mut session = Session::default();
    let generation = session
        .begin(Owner::Process(12), Target::Pid(42, true), 10, 100)
        .unwrap();
    assert_eq!(session.authorize(12, false, 999), Err(Error::Permission));
    assert_eq!(
        session.authorize(13, true, generation),
        Err(Error::Permission)
    );
    assert_eq!(
        session.authorize(12, true, generation + 1),
        Err(Error::Stale)
    );
    assert_eq!(
        session.authorize(12, true, generation).unwrap().target,
        Target::Pid(42, true)
    );
    assert_eq!(
        session.begin(Owner::Process(13), Target::Pid(44, false), 20, 100),
        Err(Error::Busy)
    );
}

#[test]
fn close_needs_quiescence_and_cutoff_never_extends_on_repeat() {
    let mut session = Session::default();
    let g = session
        .begin(Owner::Process(12), Target::Pid(42, false), 100, 100)
        .unwrap();
    session.close(g).unwrap();
    assert_eq!(session.current().unwrap().state, State::Closing);
    assert_eq!(session.seal(g, 150, false), Err(Error::Quiescing));
    assert_eq!(session.end(g, true), Err(Error::Quiescing));
    session.seal(g, 180, true).unwrap();
    session.seal(g, 200, true).unwrap();
    assert_eq!(session.current().unwrap().cut_ns, Some(180));
    session.end(g, false).unwrap();
    let next = session
        .begin(Owner::Process(13), Target::Service(1, 42), 300, 100)
        .unwrap();
    assert!(next > g);
    assert_eq!(session.finish_export(g), Err(Error::Stale));
}

#[test]
fn abandoned_export_requires_reclaim_and_a_late_ack_cannot_touch_a_new_owner() {
    let mut session = Session::default();
    let g = session
        .begin(Owner::Process(12), Target::Pid(42, false), 10, 100)
        .unwrap();
    session.start_export(g).unwrap();
    assert_eq!(session.start_export(g), Err(Error::Busy));
    session.close(g).unwrap();
    session.seal(g, 110_000_000, true).unwrap();
    assert_eq!(session.end(g, false), Err(Error::Busy));
    assert!(session.reclaimable(g, 110_000_000, false, true));
    assert!(session.reclaimable(g, 110_000_000, true, false));
    assert!(!session.reclaimable(g, 6_100_000_009, true, true));
    assert!(session.reclaimable(g, 6_100_000_010, true, true));
    session.end(g, true).unwrap();
    let next = session
        .begin(Owner::Process(13), Target::Pid(42, false), 120_000_000, 100)
        .unwrap();
    session.start_export(next).unwrap();
    assert_eq!(session.finish_export(g), Err(Error::Stale));
    assert!(session.current().unwrap().export_in_progress);
}

#[test]
fn invalid_inputs_do_not_consume_a_generation_and_kernel_owner_cannot_be_reaped() {
    let mut session = Session::default();
    for (owner, target, duration) in [
        (Owner::Process(0), Target::Pid(42, false), 100),
        (Owner::Process(12), Target::Pid(12, false), 100),
        (Owner::Process(12), Target::Pid(0, false), 100),
        (Owner::Process(12), Target::Boot, 100),
        (Owner::Process(12), Target::Service(0, 42), 100),
        (Owner::Process(12), Target::Pid(42, false), 99),
        (Owner::Process(12), Target::Pid(42, false), 60_001),
    ] {
        assert_eq!(
            session.begin(owner, target, 10, duration),
            Err(Error::Invalid)
        );
        assert!(session.current().is_none());
    }
    let g = session.begin(Owner::Kernel, Target::Boot, 10, 100).unwrap();
    assert_eq!(g, 1);
    assert!(!session.reclaimable(g, u64::MAX, false, false));
    assert_eq!(session.authorize(1, true, g), Err(Error::Permission));
}
