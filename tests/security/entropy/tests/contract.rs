// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S866-R02 host contract: the kernel entropy pool fails closed.
//!
//! The crate's own unit tests cover the donor construction; this focused test exercises the
//! public pool API the kernel uses and asserts the observable fail-closed rule: without a
//! qualified seed, no call returns bytes and the caller buffer is untouched. A weak-only pool
//! stays ineligible even after it has been mixed, and a fork child must be reseeded.

use raven_entropy::{Error, Pool, SEED_SIZE, SeedSource};

fn seed(value: u8) -> [u8; SEED_SIZE] {
    [value; SEED_SIZE]
}

#[test]
fn unseeded_pool_never_serves_bytes() {
    let mut pool = Pool::new();
    let mut out = [0xa5u8; 32];
    assert_eq!(pool.fill(&mut out), Err(Error::Unseeded));
    assert_eq!(out, [0xa5u8; 32]);
}

#[test]
fn timer_jitter_is_not_a_seed() {
    let mut pool = Pool::new();
    assert_eq!(
        pool.stir(SeedSource::TimerJitter, &seed(7)),
        Err(Error::WeakSource)
    );
    let mut out = [0xa5u8; 32];
    assert_eq!(pool.fill(&mut out), Err(Error::Unseeded));
    assert_eq!(out, [0xa5u8; 32]);
}

#[test]
fn weak_only_pool_never_serves_bytes() {
    let mut pool = Pool::new();
    pool.stir_weak(&seed(9)).expect("weak material is mixed");
    assert!(pool.is_seeded());
    assert!(!pool.is_qualified());
    let mut out = [0xa5u8; 32];
    assert_eq!(pool.fill(&mut out), Err(Error::Unseeded));
    assert_eq!(out, [0xa5u8; 32]);
}

#[test]
fn qualified_seed_serves_full_distinct_buffers() {
    let mut pool = Pool::new();
    pool.stir(SeedSource::GetEntropy, &seed(1))
        .expect("qualified seed");
    let mut first = [0u8; 32];
    assert_eq!(pool.fill(&mut first), Ok(32));
    assert_ne!(first, [0u8; 32]);
    let mut second = [0u8; 32];
    assert_eq!(pool.fill(&mut second), Ok(32));
    assert_ne!(first, second);
}

#[test]
fn fork_child_must_be_reseeded() {
    let mut parent = Pool::new();
    parent
        .stir(SeedSource::Hardware, &seed(3))
        .expect("qualified seed");
    let mut child = parent.fork_child();
    assert!(!child.is_qualified());
    let mut out = [0xa5u8; 16];
    assert_eq!(child.fill(&mut out), Err(Error::Unseeded));
    assert_eq!(out, [0xa5u8; 16]);
}
