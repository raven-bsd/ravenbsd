// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host coverage of the kernel's close and pager queues.

extern crate alloc;

#[path = "../../../kernel/src/ipc/retirement.rs"]
mod retirement;

use retirement::Queue;

#[test]
fn unsuccessful_delivery_preserves_reserved_work() {
    let mut queue = Queue::new();
    let slot = queue.reserve().unwrap();
    queue.push(&slot, 73);
    let (slot, job) = queue.take_front().unwrap();
    assert!(queue.is_empty() && !queue.unused());
    queue.push(&slot, job);
    assert_eq!(queue.pop(|_| false), Some(73));
    assert!(queue.unused());
}

#[test]
fn live_reservations_do_not_wake_receiver() {
    let mut queue = Queue::new();
    let mut link = queue.reserve().unwrap();
    assert!(queue.is_empty());
    assert!(!queue.unused());
    queue.push(&link, 1);
    assert_eq!(queue.pop(|_| true), Some(1));
    assert!(!queue.unused());
    assert!(queue.is_empty());
    queue.push(&link, 2);
    assert_eq!(queue.release(link.take()), Some(2));
    assert!(queue.unused());
}

#[test]
fn concurrent_detach_order_and_reactivation() {
    let mut queue = Queue::new();
    let slots: Vec<_> = (0..4096).map(|_| queue.reserve().unwrap()).collect();
    for (i, link) in slots.iter().enumerate().rev() {
        queue.push(link, i);
    }
    for i in (0..slots.len()).step_by(2) {
        assert_eq!(queue.withdraw(&slots[i]), Some(i));
        queue.push(&slots[i], i);
    }
    assert_eq!(queue.len(), slots.len());
    let expected = (1..4096).step_by(2).rev().chain((0..4096).step_by(2));
    assert!(queue.iter().copied().eq(expected.clone()));
    for value in expected {
        assert_eq!(queue.pop(|_| false), Some(value));
    }
    assert!(queue.is_empty() && queue.unused());
    for i in 0..4096 {
        let slot = queue.reserve().unwrap();
        queue.push(&slot, i);
        assert_eq!(queue.pop(|_| false), Some(i));
    }
}
