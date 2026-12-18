// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use alloc::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use core::{
    ffi::{c_int, c_void},
    ptr::NonNull,
};

use raven_module::ModuleTaskFn;

use super::deferred::wait;
use crate::{
    memory::heap,
    sched::{self, wait::WaitQueue},
    sync::{IrqSpinLock, Mutex},
};

struct Queue {
    outstanding: usize,
    closed: bool,
}

// Keep in step with the aligned C storage in raven_module.h.
const _: () = {
    assert!(size_of::<Queue>() <= 2 * size_of::<u64>());
    assert!(align_of::<Queue>() <= align_of::<u64>());
};

struct Task {
    next: Option<NonNull<Task>>,
    owner: NonNull<Queue>,
    function: ModuleTaskFn,
    argument: *mut c_void,
}

struct Worker {
    head: Option<NonNull<Task>>,
    tail: Option<NonNull<Task>>,
    next_id: u64,
    active: bool,
}

// SAFETY: the worker lock serializes list and owner state. A queue remains
// pinned until its accepted tasks finish. Arguments are sent to the worker by
// the module under the taskq dispatch contract.
unsafe impl Send for Worker {}

static STARTED: Mutex<bool> = Mutex::new(false);
static STATE: IrqSpinLock<Worker> = IrqSpinLock::new(Worker {
    head: None,
    tail: None,
    next_id: 1,
    active: false,
});
static WAIT: WaitQueue = WaitQueue::new();
const WORK: u64 = 0;
const TASK_LAYOUT: Layout = Layout::new::<Task>();

pub(super) unsafe extern "C" fn init(storage: *mut c_void) -> c_int {
    let mut started = STARTED.lock();
    if !*started {
        // Use a separate worker: DTrace tasks can take locks held by a caller
        // draining a timer, so tasks must not block timer dispatch.
        if let Err(error) = sched::spawn_kernel_on(0, "module-taskq", worker) {
            return c_int::from(error.0);
        }
        *started = true;
    }
    // SAFETY: the module supplies new, aligned, uniquely owned queue storage.
    unsafe {
        storage.cast::<Queue>().write(Queue {
            outstanding: 0,
            closed: false,
        });
    }
    0
}

pub(super) unsafe extern "C" fn dispatch(
    owner: *mut c_void,
    can_wait: c_int,
    function: ModuleTaskFn,
    argument: *mut c_void,
) -> u64 {
    // SAFETY: dispatch receives live initialized storage retained by the module.
    let mut owner = unsafe { NonNull::new_unchecked(owner.cast::<Queue>()) };
    {
        let _guard = STATE.lock();
        // SAFETY: every access to the owner's queue state holds this lock.
        if unsafe { owner.as_ref().closed } {
            return 0;
        }
    }
    let job = if can_wait == 0 {
        let Some(job) = heap::try_alloc_zeroed(TASK_LAYOUT).and_then(NonNull::new) else {
            return 0;
        };
        job.cast::<Task>()
    } else {
        // SAFETY: the task layout is nonempty and has a constant alignment.
        let ptr = unsafe { alloc(TASK_LAYOUT) };
        NonNull::new(ptr.cast::<Task>()).unwrap_or_else(|| handle_alloc_error(TASK_LAYOUT))
    };
    let mut state = STATE.lock();
    // SAFETY: the worker lock covers queue state and closure against enqueue.
    let queue = unsafe { owner.as_mut() };
    if queue.closed {
        drop(state);
        // SAFETY: only this thread owns the new task allocation.
        unsafe { dealloc(job.cast().as_ptr(), TASK_LAYOUT) };
        return 0;
    }
    queue.outstanding = queue
        .outstanding
        .checked_add(1)
        .expect("module task count overflow");
    // SAFETY: the new task is exclusively owned until linked under the worker lock.
    unsafe {
        job.as_ptr().write(Task {
            next: None,
            owner,
            function,
            argument,
        });
        if let Some(mut tail) = state.tail {
            tail.as_mut().next = Some(job);
        } else {
            state.head = Some(job);
        }
    }
    state.tail = Some(job);
    let id = state.next_id;
    state.next_id = id.wrapping_add(1).max(1);
    drop(state);
    WAIT.wake(0, WORK, 1);
    id
}

pub(super) unsafe extern "C" fn destroy(storage: *mut c_void) {
    // SAFETY: the module keeps live queue storage until destroy returns.
    let mut owner = unsafe { NonNull::new_unchecked(storage.cast::<Queue>()) };
    {
        let _guard = STATE.lock();
        // SAFETY: access to the owner's queue state is serialized by the lock.
        unsafe { owner.as_mut().closed = true };
    }
    let pending = || {
        let _guard = STATE.lock();
        // SAFETY: every accepted task retains the queue until it finishes.
        unsafe { owner.as_ref().outstanding != 0 }
    };
    while pending() {
        wait(&WAIT, owner.addr().get() as u64, None, pending);
    }
}

pub(super) fn idle() -> bool {
    let state = STATE.lock();
    state.head.is_none() && !state.active
}

fn take() -> Option<Task> {
    let mut state = STATE.lock();
    let first = state.head?;
    // SAFETY: the worker owns the removed allocation and no one else holds a reference to it.
    let job = unsafe { first.as_ptr().read() };
    state.head = job.next;
    if state.head.is_none() {
        state.tail = None;
    }
    state.active = true;
    drop(state);
    // SAFETY: the job is no longer reachable through the list and its contents have been moved.
    unsafe { dealloc(first.cast().as_ptr(), TASK_LAYOUT) };
    Some(job)
}

fn worker() {
    loop {
        let Some(mut job) = take() else {
            wait(&WAIT, WORK, None, || STATE.lock().head.is_none());
            continue;
        };
        // SAFETY: the accepted task pins the callback and its argument until completion.
        unsafe { (job.function)(job.argument) };
        let key = job.owner.addr().get() as u64;
        let finished = {
            let mut state = STATE.lock();
            // SAFETY: destroy cannot return while this task is outstanding.
            let queue = unsafe { job.owner.as_mut() };
            queue.outstanding = queue
                .outstanding
                .checked_sub(1)
                .expect("module task count underflow");
            state.active = false;
            queue.outstanding == 0
        };
        if finished {
            WAIT.wake(0, key, usize::MAX);
        }
    }
}
