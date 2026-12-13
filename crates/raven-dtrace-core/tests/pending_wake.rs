// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Deterministic collaborators around the exact kernel blocking function.
//! The wait/return/park control flow is compiled from the production source,
//! not reimplemented here. No real IRQ, context switch or ring is emulated.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};

use raven_abi::errno::Errno;

#[path = "../../../kernel/src/sched/block.rs"]
mod implementation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadState {
    Running,
    Blocked,
}

struct Process {
    wait_object: AtomicU64,
}

struct Thread {
    pending_wake: AtomicBool,
    interruptible: AtomicBool,
    wake_status: AtomicI64,
    block_token: AtomicU64,
    user_enter_ns: AtomicU64,
    process: Process,
    blocked: AtomicBool,
    wake_at_block_store: AtomicBool,
    kick_check: AtomicUsize,
    kick_on_check: usize,
}

impl Thread {
    fn set_state(&self, state: ThreadState) {
        self.blocked
            .store(state == ThreadState::Blocked, Ordering::SeqCst);
        // Deterministically exercise the defensive *second* pending-wake
        // branch. This does not claim a waker can acquire an already-held lock.
        if state == ThreadState::Blocked && self.wake_at_block_store.load(Ordering::SeqCst) {
            self.pending_wake.store(true, Ordering::SeqCst);
        }
    }

    fn state(&self) -> ThreadState {
        if self.blocked.load(Ordering::SeqCst) {
            ThreadState::Blocked
        } else {
            ThreadState::Running
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Park(ThreadState),
    Switch,
    Resume(isize),
}

struct Harness {
    current: Arc<Thread>,
    block_locked: bool,
    critical: bool,
    events: Vec<Event>,
    unblocks: usize,
    clock: u64,
}

thread_local! {
    static HARNESS: RefCell<Option<Harness>> = const { RefCell::new(None) };
}

static INITIALIZED: AtomicBool = AtomicBool::new(true);

fn with_harness<T>(f: impl FnOnce(&mut Harness) -> T) -> T {
    HARNESS.with_borrow_mut(|harness| f(harness.as_mut().expect("installed harness")))
}

fn install(pending: bool, at_store: bool, kick_on_check: usize) -> Arc<Thread> {
    let current = Arc::new(Thread {
        pending_wake: AtomicBool::new(pending),
        interruptible: AtomicBool::new(true),
        wake_status: AtomicI64::new(73),
        block_token: AtomicU64::new(9),
        user_enter_ns: AtomicU64::new(0),
        process: Process {
            wait_object: AtomicU64::new(0),
        },
        blocked: AtomicBool::new(false),
        wake_at_block_store: AtomicBool::new(at_store),
        kick_check: AtomicUsize::new(0),
        kick_on_check,
    });
    HARNESS.with_borrow_mut(|harness| {
        *harness = Some(Harness {
            current: Arc::clone(&current),
            block_locked: false,
            critical: false,
            events: Vec::new(),
            unblocks: 0,
            clock: 10,
        });
    });
    current
}

mod sync {
    pub struct Critical;

    pub fn critical() -> Critical {
        crate::with_harness(|h| {
            assert!(!h.critical);
            h.critical = true;
        });
        Critical
    }

    impl Drop for Critical {
        fn drop(&mut self) {
            crate::with_harness(|h| h.critical = false);
        }
    }
}

struct BlockGuard;

impl Drop for BlockGuard {
    fn drop(&mut self) {
        with_harness(|h| {
            assert!(h.block_locked);
            h.block_locked = false;
        });
    }
}

fn lock_block(_: &Thread) -> BlockGuard {
    with_harness(|h| {
        assert!(h.critical);
        assert!(!h.block_locked);
        h.block_locked = true;
    });
    BlockGuard
}

struct CpuSched {
    current: Option<Arc<Thread>>,
}

fn this_cpu() -> usize {
    0
}

fn lock_cpu(_: usize) -> Option<CpuSched> {
    Some(CpuSched {
        current: current_thread(),
    })
}

fn current_thread() -> Option<Arc<Thread>> {
    Some(with_harness(|h| Arc::clone(&h.current)))
}

fn kick_pending(thread: &Thread) -> bool {
    thread.kick_check.fetch_add(1, Ordering::SeqCst) + 1 == thread.kick_on_check
}

fn note_unblock(thread: &Thread) {
    thread.process.wait_object.store(0, Ordering::SeqCst);
    with_harness(|h| h.unblocks += 1);
}

fn thread_retiring(_: &Thread) -> bool {
    false
}

enum SwitchReason {
    Voluntary,
}

fn schedule_locked(_: SwitchReason) {
    with_harness(|h| {
        assert!(h.critical);
        assert!(!h.block_locked, "block lock held across switch");
        assert_eq!(h.current.state(), ThreadState::Blocked);
        assert_eq!(
            Arc::strong_count(&h.current),
            2,
            "blocked frame retained its Arc"
        );
        h.events.push(Event::Switch);
        h.current.set_state(ThreadState::Running);
    });
}

mod time {
    pub fn now_ns() -> u64 {
        crate::with_harness(|h| {
            h.clock += 1;
            h.clock
        })
    }
}

mod syscall {
    pub mod dtrace {
        pub mod context {
            pub fn park(thread: &crate::Thread) {
                crate::with_harness(|h| {
                    assert!(h.critical && h.block_locked, "park outside block lock");
                    h.events.push(crate::Event::Park(thread.state()));
                });
            }

            pub fn resumed(_: &crate::Thread, status: isize) {
                crate::with_harness(|h| h.events.push(crate::Event::Resume(status)));
            }
        }
    }
}

fn assert_fast_completion(thread: &Thread, expected_unblocks: usize) {
    with_harness(|h| {
        assert!(
            h.events.is_empty(),
            "pending wake was reported as a committed park: {:?}",
            h.events
        );
        assert!(!h.block_locked && !h.critical, "early return leaked a lock");
        assert_eq!(h.unblocks, expected_unblocks);
    });
    assert_eq!(thread.state(), ThreadState::Running);
    assert!(!thread.pending_wake.load(Ordering::SeqCst));
    assert!(!thread.interruptible.load(Ordering::SeqCst));
    assert_eq!(thread.process.wait_object.load(Ordering::SeqCst), 0);
    assert_eq!(thread.user_enter_ns.load(Ordering::SeqCst), 0);
}

#[test]
fn pending_wake_before_block_is_fast_completion_not_park() {
    let thread = install(true, false, 0);
    assert_eq!(implementation::block_current(), 73);
    assert_fast_completion(&thread, 0);
}

#[test]
fn pending_wake_at_final_check_is_fast_completion_not_park() {
    let thread = install(false, true, 0);
    assert_eq!(implementation::block_current(), 73);
    assert_fast_completion(&thread, 1);
}

#[test]
fn interrupt_before_block_is_not_park() {
    let thread = install(false, false, 1);
    assert_eq!(implementation::block_current(), Errno::EINTR.to_ret());
    assert_fast_completion(&thread, 0);
}

#[test]
fn interrupt_at_final_check_is_not_park() {
    let thread = install(false, false, 2);
    assert_eq!(implementation::block_current(), Errno::EINTR.to_ret());
    assert_fast_completion(&thread, 1);
}

#[test]
fn committed_wait_parks_under_lock_then_switches_and_resumes() {
    let thread = install(false, false, 0);
    assert_eq!(implementation::block_current(), 73);
    with_harness(|h| {
        assert_eq!(
            h.events,
            [
                Event::Park(ThreadState::Blocked),
                Event::Switch,
                Event::Resume(73)
            ]
        );
        assert!(!h.block_locked && !h.critical);
        assert_eq!(h.unblocks, 1);
    });
    assert_eq!(thread.state(), ThreadState::Running);
    assert_eq!(thread.user_enter_ns.load(Ordering::SeqCst), 1);
}
