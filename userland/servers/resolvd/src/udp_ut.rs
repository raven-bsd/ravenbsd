// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::cell::Cell;

#[test]
fn silent_peer_costs_one_empty_read_and_one_deadline_wait() {
    let time = Cell::new(0);
    let mut reads = 0;
    let result = until::<()>(
        500_000_000,
        || Ok(time.get()),
        || {
            reads += 1;
            Err(Errno::EAGAIN)
        },
        |ns| {
            assert_ne!(ns, 0, "zero would wait forever");
            time.set(time.get() + ns);
            Ok(())
        },
    );
    assert_eq!(result, Err(Errno::ETIMEDOUT));
    assert_eq!(time.get(), 500_000_000);
    assert_eq!(reads, 1);
}

#[test]
fn readiness_rechecks_and_invalid_datagrams_share_one_deadline() {
    let time = Cell::new(11);
    let mut replies = [
        Err(Errno::EAGAIN),
        Err(Errno::EAGAIN),
        Ok(None),
        Ok(Some(7)),
    ]
    .into_iter();
    let mut waits = alloc::vec![];
    let result = until(
        100,
        || Ok(time.get()),
        || replies.next().unwrap(),
        |ns| {
            waits.push(ns);
            time.set(time.get() + 10);
            Ok(())
        },
    );
    assert_eq!(result, Ok(7));
    assert_eq!(waits, [89, 79]);
    assert_eq!(until(10, || Ok(1), || Ok(Some(3)), |_| panic!()), Ok(3));
    assert_eq!(
        until::<()>(10, || Ok(1), || Err(Errno::EIO), |_| panic!()),
        Err(Errno::EIO)
    );
}
