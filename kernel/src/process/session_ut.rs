// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Session login-name unit tests.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use super::*;

const SESSION_A: u64 = 9_100;
const SESSION_B: u64 = 9_101;
const SESSION_C: u64 = 9_102;
const SESSION_D: u64 = 9_103;

#[test]
fn setlogin_round_trips_and_reports_set() {
    create(SESSION_A);
    assert_eq!(login(SESSION_A), Vec::<u8>::new());
    set_login(SESSION_A, b"alice").unwrap();
    assert_eq!(login(SESSION_A), b"alice");
    assert!(state(SESSION_A).unwrap().is_set());
    remove(SESSION_A);
}

#[test]
fn the_name_length_follows_maxlogname() {
    create(SESSION_B);
    assert_eq!(set_login(SESSION_B, b"0123456789abcdef"), Ok(()));
    assert_eq!(login(SESSION_B).len(), 16);
    assert_eq!(
        set_login(SESSION_B, b"0123456789abcdefg"),
        Err(Errno::EINVAL)
    );
    assert_eq!(login(SESSION_B), b"0123456789abcdef");
    // A too-long second write must not change the stored name.
    assert_eq!(set_login(SESSION_B, &[b'x'; 17]), Err(Errno::EINVAL));
    assert_eq!(login(SESSION_B), b"0123456789abcdef");
    remove(SESSION_B);
}

#[test]
fn sessions_are_isolated() {
    create(SESSION_A);
    create(SESSION_B);
    set_login(SESSION_A, b"alice").unwrap();
    set_login(SESSION_B, b"bob").unwrap();
    assert_eq!(login(SESSION_A), b"alice");
    assert_eq!(login(SESSION_B), b"bob");
    remove(SESSION_A);
    remove(SESSION_B);
}

#[test]
fn a_new_session_starts_empty_and_the_last_exit_clears() {
    create(SESSION_C);
    set_login(SESSION_C, b"alice").unwrap();
    create(SESSION_C);
    assert_eq!(login(SESSION_C), Vec::<u8>::new());
    assert!(!state(SESSION_C).unwrap().is_set());

    set_login(SESSION_C, b"bob").unwrap();
    // The registry is empty in this unit context: the last process is gone.
    release(SESSION_C, 9_103);
    assert_eq!(login(SESSION_C), Vec::<u8>::new());
    // The session entry is gone with its last process.
    assert!(state(SESSION_C).is_none());
    remove(SESSION_C);
}

#[test]
fn the_last_session_exit_removes_the_entry() {
    create(SESSION_A);
    set_login(SESSION_A, b"alice").unwrap();
    assert!(state(SESSION_A).is_some());

    release(SESSION_A, SESSION_A);
    assert_eq!(login(SESSION_A), Vec::<u8>::new());
    assert!(state(SESSION_A).is_none());
    remove(SESSION_A);
}

#[test]
fn a_surviving_child_keeps_the_name_after_the_leader_exits() {
    create(SESSION_C);
    set_login(SESSION_C, b"leader").unwrap();
    // leader exits, child is still live in the same session.
    assert!(keep_for_survivor(
        SESSION_C,
        9_103,
        &[(9_103, SESSION_C, false), (9_104, SESSION_C, true)]
    ));
    // Once the child is the exiting process, no live holder remains.
    assert!(!keep_for_survivor(
        SESSION_C,
        9_104,
        &[(9_103, SESSION_C, false), (9_104, SESSION_C, false)]
    ));
    // A live process in another session is not a holder.
    assert!(!keep_for_survivor(
        SESSION_C,
        9_103,
        &[(9_103, SESSION_C, false), (9_104, SESSION_B, true)]
    ));
    remove(SESSION_C);
}

#[test]
fn the_last_member_setsid_removes_the_old_entry() {
    create(SESSION_A);
    set_login(SESSION_A, b"alice").unwrap();
    // setsid: the only member moves to a new session keyed by its own pid.
    move_process(SESSION_A, SESSION_B, 9_200);
    // The old entry goes with its last member; the new session exists and is unset.
    assert!(state(SESSION_A).is_none());
    assert_eq!(login(SESSION_A), Vec::<u8>::new());
    assert!(state(SESSION_B).is_some());
    assert!(!state(SESSION_B).unwrap().is_set());
    remove(SESSION_B);
}

#[test]
fn a_surviving_child_keeps_the_old_entry() {
    create(SESSION_C);
    set_login(SESSION_C, b"leader").unwrap();
    // The parent leaves through setsid into SESSION_D; the live child still holds the
    // old sid, so release() keeps the entry (the rule setsid's move_process applies).
    assert!(keep_for_survivor(
        SESSION_C,
        9_200,
        &[(9_200, SESSION_D, true), (9_201, SESSION_C, true)]
    ));
    // Once that child exits there is no live holder and the entry is removed.
    assert!(!keep_for_survivor(
        SESSION_C,
        9_201,
        &[(9_200, SESSION_D, true), (9_201, SESSION_C, false)]
    ));
    release(SESSION_C, 9_201);
    assert!(state(SESSION_C).is_none());
}

#[test]
fn an_unknown_session_has_no_name() {
    remove(SESSION_D);
    assert_eq!(login(SESSION_D), Vec::<u8>::new());
    assert!(state(SESSION_D).is_none());
    // A write to an unknown sid creates the entry (a session that has not run setsid yet).
    set_login(SESSION_D, b"carol").unwrap();
    assert_eq!(login(SESSION_D), b"carol");
    remove(SESSION_D);
}
