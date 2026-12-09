// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S908 revocation retention tests.
//!
//! The tests drive the production state machine with a mock invalidation outcome
//! (`Complete`, `TimedOut`, `Failed`) and check the real `IovaAllocator` and a
//! mock frame allocator. A delayed or failed invalidation must keep both the
//! IOVA and the frames unavailable; a later confirmed invalidation releases them
//! exactly once.

use super::*;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use raven_iommu::{IovaAllocator, PAGE_SIZE};

const START: u64 = 0x10_0000;
const END: u64 = 0x20_0000;
const LEN: u64 = 2 * PAGE_SIZE;

fn allocator() -> IovaAllocator {
    IovaAllocator::new(START, END).expect("valid IOVA range")
}

/// A frame allocator stand-in: a frame leaves the free list when handed out and
/// only a confirmed revocation puts it back.
struct MockFrames {
    free: Vec<u64>,
}

impl MockFrames {
    fn new() -> Self {
        Self {
            free: vec![0x1000, 0x2000, 0x3000, 0x4000],
        }
    }

    fn take(&mut self) -> u64 {
        self.free.remove(0)
    }

    fn release(&mut self, address: u64) {
        if !self.free.contains(&address) {
            self.free.push(address);
        }
    }

    fn reusable(&self, address: u64) -> bool {
        self.free.contains(&address)
    }
}

#[test]
fn the_invalidation_states_are_distinct() {
    assert_ne!(Invalidation::Complete.text(), Invalidation::TimedOut.text());
    assert_ne!(Invalidation::TimedOut.text(), Invalidation::Failed.text());
    assert_ne!(Invalidation::Complete.text(), Invalidation::Failed.text());
}

#[test]
fn a_confirmed_invalidation_returns_the_iova_and_frames() {
    let mut allocator = allocator();
    let total = allocator.free_bytes();
    let iova = allocator.allocate(LEN, PAGE_SIZE).expect("IOVA");
    let frames = vec![0x1000, 0x2000];
    let mut revocations = Revocations::new();

    let revoked = revocations.revoke(
        &mut allocator,
        iova,
        LEN,
        frames.clone(),
        None,
        Invalidation::Complete,
    );

    match revoked {
        Revoked::Confirmed(released) => {
            assert_eq!(released.len(), 1);
            assert_eq!(released[0].iova, iova);
            assert_eq!(released[0].len, LEN);
            assert_eq!(released[0].frames, frames);
        }
        Revoked::Retained => panic!("a completed invalidation retained the mapping"),
    }
    assert_eq!(revocations.retained(), 0);
    assert_eq!(allocator.free_bytes(), total);
}

#[test]
fn a_delayed_invalidation_keeps_the_iova_and_frames_unavailable() {
    let mut allocator = allocator();
    let total = allocator.free_bytes();
    let mut frames = MockFrames::new();
    let backing = vec![frames.take(), frames.take()];
    let iova = allocator.allocate(LEN, PAGE_SIZE).expect("IOVA");
    let mut revocations = Revocations::new();

    let revoked = revocations.revoke(
        &mut allocator,
        iova,
        LEN,
        backing.clone(),
        None,
        Invalidation::TimedOut,
    );

    assert!(matches!(revoked, Revoked::Retained));
    assert_eq!(revocations.retained(), 1);
    assert_eq!(allocator.free_bytes(), total - LEN);
    assert!(!frames.reusable(backing[0]));
    assert!(!frames.reusable(backing[1]));

    let next = allocator.allocate(LEN, PAGE_SIZE).expect("second IOVA");
    assert_ne!(next, iova, "a retained IOVA was handed out again");
    assert_eq!(allocator.free_bytes(), total - 2 * LEN);
}

#[test]
fn a_failed_invalidation_keeps_the_iova_and_frames_unavailable() {
    let mut allocator = allocator();
    let total = allocator.free_bytes();
    let mut frames = MockFrames::new();
    let backing = vec![frames.take(), frames.take()];
    let iova = allocator.allocate(LEN, PAGE_SIZE).expect("IOVA");
    let mut revocations = Revocations::new();

    let revoked = revocations.revoke(
        &mut allocator,
        iova,
        LEN,
        backing.clone(),
        None,
        Invalidation::Failed,
    );

    assert!(matches!(revoked, Revoked::Retained));
    assert_eq!(revocations.retained(), 1);
    assert_eq!(allocator.free_bytes(), total - LEN);
    assert!(!frames.reusable(backing[0]));
    assert!(!frames.reusable(backing[1]));
}

#[test]
fn an_unremovable_mapping_is_retained_with_its_quota() {
    let mut allocator = allocator();
    let total = allocator.free_bytes();
    let iova = allocator.allocate(LEN, PAGE_SIZE).expect("IOVA");
    let quota = Arc::new(AtomicU64::new(LEN));
    let mut revocations = Revocations::new();

    revocations.retain(iova, LEN, vec![0x1000, 0x2000], Some(Arc::clone(&quota)));

    assert_eq!(revocations.retained(), 1);
    assert_eq!(allocator.free_bytes(), total - LEN);
    let released = revocations.confirm(&mut allocator);
    assert!(
        released.is_empty(),
        "an unremovable mapping was released by a later invalidation"
    );
    assert_eq!(revocations.retained(), 1);
    assert_eq!(allocator.free_bytes(), total - LEN);
    assert_eq!(
        quota.load(Ordering::Acquire),
        LEN,
        "a quarantined mapping released its DMA quota"
    );
}

#[test]
fn confirmation_releases_a_delayed_mapping_exactly_once() {
    let mut allocator = allocator();
    let total = allocator.free_bytes();
    let mut frames = MockFrames::new();
    let first_backing = vec![frames.take(), frames.take()];
    let first = allocator.allocate(LEN, PAGE_SIZE).expect("first IOVA");
    let mut revocations = Revocations::new();
    let delayed = revocations.revoke(
        &mut allocator,
        first,
        LEN,
        first_backing.clone(),
        None,
        Invalidation::TimedOut,
    );
    assert!(matches!(delayed, Revoked::Retained));
    assert_eq!(revocations.retained(), 1);

    let second_backing = vec![frames.take(), frames.take()];
    let second = allocator.allocate(LEN, PAGE_SIZE).expect("second IOVA");
    let confirmed = revocations.revoke(
        &mut allocator,
        second,
        LEN,
        second_backing.clone(),
        None,
        Invalidation::Complete,
    );

    match confirmed {
        Revoked::Confirmed(released) => {
            assert_eq!(released.len(), 2);
            assert_eq!(released[0].iova, first);
            assert_eq!(released[0].frames, first_backing);
            assert_eq!(released[1].iova, second);
            assert_eq!(released[1].frames, second_backing);
            for entry in released {
                for frame in entry.frames {
                    frames.release(frame);
                }
            }
        }
        Revoked::Retained => panic!("a completed invalidation retained the mapping"),
    }
    assert_eq!(revocations.retained(), 0);
    assert_eq!(allocator.free_bytes(), total);
    assert!(frames.reusable(first_backing[0]));
    assert!(frames.reusable(second_backing[0]));

    let again = revocations.confirm(&mut allocator);
    assert!(again.is_empty(), "confirmation released the mapping twice");
    assert_eq!(allocator.free_bytes(), total);
}
