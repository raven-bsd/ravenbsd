// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::{
    ffi::{c_int, c_void},
    ptr::NonNull,
};

use raven_module::ModuleCalloutFn;

use crate::{
    sched::{self, wait::WaitQueue},
    sync::{IrqSpinLock, Mutex},
    time,
};

struct Callback {
    function: ModuleCalloutFn,
    argument: *mut c_void,
}

struct Callout {
    next: Option<NonNull<Callout>>,
    pending: Option<Callback>,
    deadline: u64,
    drained: bool,
}

// Keep in step with the aligned C storage in raven_module.h.
const _: () = {
    assert!(size_of::<Callout>() <= 6 * size_of::<u64>());
    assert!(align_of::<Callout>() <= align_of::<u64>());
};

struct Queue {
    first: Option<NonNull<Callout>>,
    running: Option<NonNull<Callout>>,
}

// SAFETY: the queue lock protects the links and callback fields. The module pins
// the nodes and arguments until drain and accepts callbacks on the worker thread.
unsafe impl Send for Queue {}

impl Queue {
    fn deadline(&self) -> Option<u64> {
        // SAFETY: the module retains the queued node; the queue lock protects it.
        self.first.map(|node| unsafe { node.as_ref().deadline })
    }

    fn remove(&mut self, node: NonNull<Callout>) -> bool {
        let mut link = &mut self.first;
        while let Some(mut pending) = *link {
            // SAFETY: every node reachable through the list is live and accessible
            // exclusively under the queue lock.
            let entry = unsafe { pending.as_mut() };
            if pending == node {
                *link = entry.next.take();
                entry.pending = None;
                return true;
            }
            link = &mut entry.next;
        }
        false
    }

    fn insert(&mut self, mut node: NonNull<Callout>, deadline: u64, callback: Callback) {
        let mut link = &mut self.first;
        while let Some(mut pending) = *link {
            // SAFETY: the queued node is live, exclusively accessed under the lock.
            let entry = unsafe { pending.as_mut() };
            if entry.deadline > deadline {
                break;
            }
            link = &mut entry.next;
        }
        // SAFETY: reset owns a live initialized node and removed any earlier
        // queue entry for it. It cannot alias another node in the list.
        let entry = unsafe { node.as_mut() };
        entry.next = link.replace(node);
        entry.pending = Some(callback);
        entry.deadline = deadline;
    }
}

static STARTED: Mutex<bool> = Mutex::new(false);
static QUEUE: IrqSpinLock<Queue> = IrqSpinLock::new(Queue {
    first: None,
    running: None,
});
static WAIT: WaitQueue = WaitQueue::new();
const WORK: u64 = 0;

pub(super) extern "C" fn prepare() -> c_int {
    let mut started = STARTED.lock();
    if !*started {
        if let Err(error) = sched::spawn_kernel_on(0, "module-callout", worker) {
            return c_int::from(error.0);
        }
        *started = true;
    }
    0
}

pub(super) unsafe extern "C" fn init(storage: *mut c_void) {
    // SAFETY: the module supplies new aligned storage unreachable by the worker.
    unsafe {
        storage.cast::<Callout>().write(Callout {
            next: None,
            pending: None,
            deadline: 0,
            drained: false,
        });
    }
}

pub(super) unsafe extern "C" fn reset(
    storage: *mut c_void,
    ticks: c_int,
    function: ModuleCalloutFn,
    argument: *mut c_void,
) -> c_int {
    // SAFETY: the caller passes live initialized storage at a stable address.
    let node = unsafe { NonNull::new_unchecked(storage.cast::<Callout>()) };
    let mut queue = QUEUE.lock();
    // SAFETY: the node is initialized and its fields are protected by this lock.
    if unsafe { node.as_ref().drained } {
        return 0;
    }
    let replaced = queue.remove(node);
    let delay = (ticks.max(1) as u64)
        .saturating_mul(1_000_000_000)
        .div_ceil(u64::from(crate::arch::timer::HZ));
    let deadline = time::now_ns().saturating_add(delay);
    queue.insert(node, deadline, Callback { function, argument });
    let first = queue.first == Some(node);
    drop(queue);
    if first {
        WAIT.wake(0, WORK, 1);
    }
    c_int::from(replaced)
}

pub(super) unsafe extern "C" fn drain(storage: *mut c_void) {
    // SAFETY: the caller owns the initialized storage through the end of drain.
    let mut node = unsafe { NonNull::new_unchecked(storage.cast::<Callout>()) };
    {
        let mut queue = QUEUE.lock();
        // SAFETY: the queue lock serializes changes, including self-rearms.
        unsafe { node.as_mut().drained = true };
        queue.remove(node);
    }
    let key = node.addr().get() as u64;
    while QUEUE.lock().running == Some(node) {
        wait(key, None, || QUEUE.lock().running == Some(node));
    }
}

pub(super) fn idle() -> bool {
    let queue = QUEUE.lock();
    queue.first.is_none() && queue.running.is_none()
}

fn run_ready() -> bool {
    let (node, callback) = {
        let mut queue = QUEUE.lock();
        let Some(mut node) = queue.first else {
            return false;
        };
        // SAFETY: the first pending node remains live under the queue lock.
        let entry = unsafe { node.as_mut() };
        if entry.deadline > time::now_ns() {
            return false;
        }
        queue.first = entry.next.take();
        queue.running = Some(node);
        (node, entry.pending.take().expect("queued module callout"))
    };
    // SAFETY: drain must wait until `running` is cleared, retaining executable
    // module code and the callback argument until the callback has returned.
    unsafe { (callback.function)(callback.argument) };
    let key = node.addr().get() as u64;
    QUEUE.lock().running = None;
    WAIT.wake(0, key, usize::MAX);
    true
}

fn worker() {
    loop {
        if run_ready() {
            continue;
        }
        let deadline = QUEUE.lock().deadline();
        wait(WORK, deadline, || {
            QUEUE.lock().deadline() == deadline && deadline.is_none_or(|ns| ns > time::now_ns())
        });
    }
}

fn wait(key: u64, deadline: Option<u64>, sleeping: impl FnOnce() -> bool) {
    let id = sched::current_thread().expect("module callout thread").id;
    let token = sched::begin_block().expect("module callout wait token");
    if WAIT.enqueue_if(0, key, || Ok(sleeping())) == Ok(true) {
        if let Some(deadline) = deadline {
            sched::add_sleep(token, deadline, 0);
        }
        let _ = sched::block_current();
        WAIT.remove(0, key, id);
    }
    sched::end_block(token);
}
