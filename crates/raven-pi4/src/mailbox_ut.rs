// SPDX-License-Identifier: BSD-3-Clause
use crate::mailbox::{receive, receive_with_wait};

#[test]
fn sleeping_monitor_waits_for_its_reply_without_popping_other_owners() {
    let waits = std::cell::Cell::new(0);
    let display = 0xc001_0008;
    let read = |reg| match reg {
        0x18 => Some(if waits.get() == 0 { 1 << 30 } else { 0 }),
        0x10 if waits.get() == 1 => Some(0xc002_0008),
        0x10 | 0 if waits.get() == 2 => Some(display),
        _ => panic!("unexpected register access"),
    };
    assert!(receive_with_wait(display, 3, read, || waits.set(waits.get() + 1)));
    assert_eq!(waits.get(), 2);
    assert!(receive_with_wait(display, 1, read, || panic!("ready")));
}

#[test]
fn monitor_wait_is_bounded_even_without_a_reply() {
    let mut waits = 0;
    assert!(!receive_with_wait(8, 501, |_| Some(1 << 30), || waits += 1));
    assert_eq!(waits, 500);
    assert!(!receive_with_wait(
        8,
        501,
        |_| None,
        || panic!("failed read")
    ));
}

#[test]
fn display_and_platform_replies_share_channel_without_stealing() {
    let display = 0xc001_0008;
    let platform = 0xc002_0008;
    let mut fifo = std::collections::VecDeque::from([platform, display]);
    let mut read = |reg| match reg {
        0x18 => Some(if fifo.is_empty() { 1 << 30 } else { 0 }),
        0x10 => fifo.front().copied(),
        0 => fifo.pop_front(),
        _ => panic!("unexpected register"),
    };
    assert!(!receive(display, 3, &mut read));
    assert!(receive(platform, 1, &mut read));
    assert!(receive(display, 1, &mut read));
    assert!(!receive(display, 1, &mut read));
}
