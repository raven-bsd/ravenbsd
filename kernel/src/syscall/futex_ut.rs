// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S935 host conformance for the futex record table.
//!
//! These tests exercise the private record table through the same stubs the S905 fixture
//! compiles the real `futex.rs` against: a colliding thread must keep its own cached record,
//! completion must reach it without a global vector, and a released slot must not cut the
//! probe chain of a later thread.

use alloc::sync::Arc;

use super::*;
use crate::process::Process;
use crate::sched::thread;

fn new_thread(id: u64) -> Arc<Thread> {
    Arc::new(thread::Thread::new(
        id,
        Arc::new(Process::new(
            process::current().map_or(1, |process| process.id),
        )),
    ))
}

#[test]
fn colliding_thread_reuses_its_own_record() {
    let first = new_thread(5);
    let colliding = new_thread(5 + MAX_THREADS as u64);
    let first_record = take_thread_record(&first);
    let colliding_record = take_thread_record(&colliding);
    let again = take_thread_record(&colliding);
    assert!(Arc::ptr_eq(&colliding_record, &again));
    assert!(!Arc::ptr_eq(&first_record, &colliding_record));
    assert_eq!(again.thread_id, colliding.id);
    remove_thread(first.id);
    remove_thread(colliding.id);
}

#[test]
fn completion_reaches_the_published_record() {
    let owner = new_thread(17);
    let record = take_thread_record(&owner);
    assert!(take_thread(owner.id).is_none());
    register(Arc::clone(&record));
    let found = take_thread(owner.id).expect("registered record is found by thread id");
    assert!(Arc::ptr_eq(&record, &found));
    let _ = unlink_record(owner.id, false);
    assert!(take_thread(owner.id).is_none());
    remove_thread(owner.id);
}

#[test]
fn released_slot_does_not_hide_a_later_probe() {
    let first = new_thread(23);
    let colliding = new_thread(23 + MAX_THREADS as u64);
    let _first_record = take_thread_record(&first);
    let colliding_record = take_thread_record(&colliding);
    release_thread_record(first.id);
    let found = take_thread_record(&colliding);
    assert!(Arc::ptr_eq(&colliding_record, &found));
    remove_thread(first.id);
    remove_thread(colliding.id);
}

#[test]
fn waiters_len_counts_registered_records_only() {
    let owner = new_thread(41);
    let record = take_thread_record(&owner);
    let base = waiters_len();
    register(Arc::clone(&record));
    assert_eq!(waiters_len(), base + 1);
    let _ = unlink_record(owner.id, false);
    assert_eq!(waiters_len(), base);
    remove_thread(owner.id);
}
