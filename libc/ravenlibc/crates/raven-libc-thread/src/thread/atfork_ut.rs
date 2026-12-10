// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::sync::atomic::{AtomicUsize, Ordering};

static ORDER: AtomicUsize = AtomicUsize::new(0);
static FIRST: AtomicUsize = AtomicUsize::new(0);
static SECOND: AtomicUsize = AtomicUsize::new(0);

fn first() {
    FIRST.store(ORDER.fetch_add(1, Ordering::AcqRel) + 1, Ordering::Release);
}

fn second() {
    SECOND.store(ORDER.fetch_add(1, Ordering::AcqRel) + 1, Ordering::Release);
}

fn callback_0() {
    record(0);
}
fn callback_1() {
    record(1);
}
fn callback_2() {
    record(2);
}
fn callback_3() {
    record(3);
}
fn callback_4() {
    record(4);
}
fn callback_5() {
    record(5);
}
fn callback_6() {
    record(6);
}
fn callback_7() {
    record(7);
}

/// One distinct callback per concurrent registrant, so a slot that mixes registrations is
/// visible as three different addresses.
const CONCURRENT: [fn(); 8] = [
    callback_0, callback_1, callback_2, callback_3, callback_4, callback_5, callback_6, callback_7,
];

/// The callback id invoked at each position of the last run.
static CALL_ORDER: [AtomicUsize; 8] = [const { AtomicUsize::new(usize::MAX) }; 8];
static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

fn record(id: usize) {
    let position = CALL_COUNT.fetch_add(1, Ordering::AcqRel);
    if let Some(slot) = CALL_ORDER.get(position) {
        slot.store(id, Ordering::Release);
    }
}

fn reset_calls() {
    CALL_COUNT.store(0, Ordering::Release);
    for slot in &CALL_ORDER {
        slot.store(usize::MAX, Ordering::Release);
    }
}

#[test]
fn the_table_starts_empty() {
    let _serial = crate::test_support::serial();
    clear();
    assert_eq!(count(), 0);
}

#[test]
fn registration_increments_the_count() {
    let _serial = crate::test_support::serial();
    clear();
    assert_eq!(pthread_atfork(Some(first), None, None), Ok(()));
    assert_eq!(count(), 1);
    assert_eq!(pthread_atfork(None, Some(second), None), Ok(()));
    assert_eq!(count(), 2);
    clear();
}

#[test]
fn the_table_is_bounded_at_128() {
    let _serial = crate::test_support::serial();
    clear();
    for _ in 0..ATFORK_MAX {
        assert_eq!(pthread_atfork(None, None, None), Ok(()));
    }
    assert_eq!(pthread_atfork(None, None, None), Err(ENOMEM));
    clear();
}

#[test]
fn prepare_handlers_run_in_reverse_order() {
    let _serial = crate::test_support::serial();
    clear();
    ORDER.store(0, Ordering::Release);
    FIRST.store(0, Ordering::Release);
    SECOND.store(0, Ordering::Release);
    pthread_atfork(Some(first), None, None).unwrap();
    pthread_atfork(Some(second), None, None).unwrap();
    run_prepare();
    // second is registered later, so it runs first.
    assert_eq!(SECOND.load(Ordering::Acquire), 1);
    assert_eq!(FIRST.load(Ordering::Acquire), 2);
    clear();
}

#[test]
fn after_handlers_run_in_registration_order() {
    let _serial = crate::test_support::serial();
    clear();
    ORDER.store(0, Ordering::Release);
    FIRST.store(0, Ordering::Release);
    SECOND.store(0, Ordering::Release);
    pthread_atfork(None, Some(first), None).unwrap();
    pthread_atfork(None, Some(second), None).unwrap();
    run_after(false);
    assert_eq!(FIRST.load(Ordering::Acquire), 1);
    assert_eq!(SECOND.load(Ordering::Acquire), 2);
    clear();
}

#[test]
fn child_handlers_are_separate_from_parent_handlers() {
    let _serial = crate::test_support::serial();
    clear();
    ORDER.store(0, Ordering::Release);
    FIRST.store(0, Ordering::Release);
    SECOND.store(0, Ordering::Release);
    pthread_atfork(None, Some(first), Some(second)).unwrap();
    run_after(true);
    assert_eq!(SECOND.load(Ordering::Acquire), 1);
    assert_eq!(FIRST.load(Ordering::Acquire), 0);
    clear();
}

#[test]
fn the_handler_lock_is_rank_one() {
    assert_eq!(RANK, crate::sync::rank::ATFORK);
    let _serial = crate::test_support::serial();
    clear();
    let kernel = crate::test_support::MockKernel::new();
    lock_handlers(&kernel);
    unlock_handlers(&kernel);
}

#[test]
fn destroy_and_clear_are_stable() {
    let _serial = crate::test_support::serial();
    clear();
    clear();
    assert_eq!(count(), 0);
}

/// S889-R01 (RL-06): every successful concurrent registration owns one slot, published as one
/// complete prepare/parent/child triplet, and the handlers keep the registered order.
#[test]
fn atfork_concurrent_registration_publishes_complete_triplets() {
    let _serial = crate::test_support::serial();
    crate::state_probe::set_need_locks(1);
    let kernel = crate::test_support::MockKernel::new();
    for _round in 0..16 {
        clear();
        let barrier = std::sync::Barrier::new(CONCURRENT.len());
        std::thread::scope(|scope| {
            for callback in CONCURRENT {
                let barrier = &barrier;
                let kernel = &kernel;
                scope.spawn(move || {
                    barrier.wait();
                    assert_eq!(
                        pthread_atfork_with(kernel, Some(callback), Some(callback), Some(callback)),
                        Ok(())
                    );
                });
            }
        });
        assert_eq!(
            count(),
            CONCURRENT.len(),
            "a successful registration was lost"
        );
        let mut owner = [usize::MAX; 8];
        let mut seen = [false; 8];
        for index in 0..CONCURRENT.len() {
            let prepare = PREPARE[index].load(Ordering::Acquire);
            let parent = PARENT[index].load(Ordering::Acquire);
            let child = CHILD[index].load(Ordering::Acquire);
            assert_eq!(prepare, parent, "slot {index} holds a mixed registration");
            assert_eq!(parent, child, "slot {index} holds a mixed registration");
            let position = CONCURRENT
                .iter()
                .position(|callback| *callback as *const () as usize == prepare)
                .unwrap_or_else(|| panic!("slot {index} holds no published callback"));
            assert!(!seen[position], "callback {position} owns two slots");
            seen[position] = true;
            owner[index] = position;
        }
        assert!(seen.iter().all(|registered| *registered));

        reset_calls();
        run_prepare();
        assert_eq!(CALL_COUNT.load(Ordering::Acquire), CONCURRENT.len());
        for position in 0..CONCURRENT.len() {
            let expected = owner[CONCURRENT.len() - 1 - position];
            assert_eq!(
                CALL_ORDER[position].load(Ordering::Acquire),
                expected,
                "prepare handler {position} did not run in reverse registration order"
            );
        }

        reset_calls();
        run_after(false);
        assert_eq!(CALL_COUNT.load(Ordering::Acquire), CONCURRENT.len());
        for position in 0..CONCURRENT.len() {
            assert_eq!(
                CALL_ORDER[position].load(Ordering::Acquire),
                owner[position],
                "parent handler {position} did not run in registration order"
            );
        }

        reset_calls();
        run_after(true);
        assert_eq!(CALL_COUNT.load(Ordering::Acquire), CONCURRENT.len());
        for position in 0..CONCURRENT.len() {
            assert_eq!(
                CALL_ORDER[position].load(Ordering::Acquire),
                owner[position],
                "child handler {position} did not run in registration order"
            );
        }
    }
    clear();
    crate::state_probe::set_need_locks(0);
}

/// S889-R02 (RL-06): registration takes the handler-list lock, so the ordinary fork path (which
/// holds the same lock) can never observe a partly published slot.
#[test]
fn registration_waits_for_the_handler_lock() {
    let _serial = crate::test_support::serial();
    crate::state_probe::set_need_locks(1);
    let kernel = crate::test_support::MockKernel::new();
    clear();
    lock_handlers(&kernel);
    std::thread::scope(|scope| {
        let shared = &kernel;
        scope.spawn(move || {
            assert_eq!(
                pthread_atfork_with(shared, Some(first), Some(first), Some(first)),
                Ok(())
            );
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut contended = false;
        while std::time::Instant::now() < deadline {
            if LOCK.load(Ordering::Acquire) == i32::MIN + 2 {
                contended = true;
                break;
            }
            std::thread::yield_now();
        }
        assert!(contended, "registration did not wait for the handler lock");
        assert_eq!(
            count(),
            0,
            "registration published while the handler lock was held"
        );
        unlock_handlers(&kernel);
    });
    assert_eq!(count(), 1);
    clear();
    crate::state_probe::set_need_locks(0);
}

/// S889-R02: a full table returns `ENOMEM` and publishes nothing.
#[test]
fn a_full_table_returns_enomem_and_publishes_nothing() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    clear();
    for _ in 0..ATFORK_MAX - 1 {
        assert_eq!(pthread_atfork_with(&kernel, None, None, None), Ok(()));
    }
    assert_eq!(
        pthread_atfork_with(&kernel, Some(first), Some(first), Some(first)),
        Ok(())
    );
    assert_eq!(count(), ATFORK_MAX);
    let last = PREPARE[ATFORK_MAX - 1].load(Ordering::Acquire);
    assert_eq!(last, first as *const () as usize);
    assert_eq!(
        pthread_atfork_with(&kernel, Some(second), Some(second), Some(second)),
        Err(ENOMEM)
    );
    assert_eq!(count(), ATFORK_MAX);
    assert_eq!(
        PREPARE[ATFORK_MAX - 1].load(Ordering::Acquire),
        last,
        "the rejected registration overwrote the last slot"
    );
    clear();
}
