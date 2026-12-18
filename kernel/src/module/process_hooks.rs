// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Process image lifetime notifications for the signed tracing engine.

use core::{
    ffi::{c_int, c_void},
    ptr,
    sync::atomic::Ordering::{Acquire, Release},
};

use raven_abi::errno::Errno;
use raven_module::ModuleProcessChangeFn;

use super::deferred::wait;
use crate::{process::Process, sched::wait::WaitQueue, sync::IrqSpinLock};

struct Watch {
    accepting: bool,
    callback: Option<ModuleProcessChangeFn>,
    active: usize,
    closing: bool,
}

static WATCH: IrqSpinLock<Watch> = IrqSpinLock::new(Watch {
    accepting: false,
    callback: None,
    active: 0,
    closing: false,
});
static QUIESCENT: WaitQueue = WaitQueue::new();

pub(super) fn prepare() {
    WATCH.lock().accepting = true;
}

pub(super) fn clear() {
    WATCH.lock().accepting = false;
    unwatch();
}

pub(super) extern "C" fn watch(change: ModuleProcessChangeFn) -> c_int {
    let mut watch = WATCH.lock();
    if !watch.accepting {
        return c_int::from(Errno::ENXIO.0);
    }
    if watch.callback.is_some() || watch.closing {
        return c_int::from(Errno::EBUSY.0);
    }
    watch.callback = Some(change);
    0
}

pub(super) extern "C" fn unwatch() {
    let owns_close = {
        let mut watch = WATCH.lock();
        if watch.callback.is_none() {
            return;
        }
        let owns_close = !watch.closing;
        watch.closing = true;
        owns_close
    };
    if !owns_close {
        while WATCH.lock().closing {
            wait(&QUIESCENT, 0, None, || WATCH.lock().closing);
        }
        return;
    }
    while WATCH.lock().active != 0 {
        wait(&QUIESCENT, 0, None, || WATCH.lock().active != 0);
    }
    {
        let mut watch = WATCH.lock();
        watch.callback = None;
        watch.closing = false;
    }
    QUIESCENT.wake(0, 0, usize::MAX);
}

pub(crate) fn fork(process: &Process, child: &Process) {
    publish(process, ptr::from_ref(child).cast());
}

pub(crate) fn retire(process: &Process) {
    publish(process, ptr::null());
}

fn publish(process: &Process, child: *const c_void) {
    let callback = {
        let mut watch = WATCH.lock();
        if watch.closing || !watch.accepting {
            return;
        }
        let Some(callback) = watch.callback else {
            return;
        };
        watch.active = watch
            .active
            .checked_add(1)
            .expect("process callback overflow");
        callback
    };
    // SAFETY: the watch pins the callback until it returns, and the processes are
    // borrowed by the kernel fork, exec or exit path for the duration of this call.
    unsafe { callback(ptr::from_ref(process).cast(), child) };
    let done = {
        let mut watch = WATCH.lock();
        watch.active = watch
            .active
            .checked_sub(1)
            .expect("process callback underflow");
        watch.active == 0
    };
    if done {
        QUIESCENT.wake(0, 0, usize::MAX);
    }
}

pub(super) unsafe extern "C" fn helper_get(process: *const c_void) -> *mut c_void {
    // SAFETY: the module presents a process token borrowed for the current call.
    unsafe { &*process.cast::<Process>() }
        .module_helper
        .load(Acquire)
}

pub(super) unsafe extern "C" fn helper_set(process: *const c_void, helper: *mut c_void) {
    // SAFETY: the module presents a process token borrowed for the current call.
    unsafe { &*process.cast::<Process>() }
        .module_helper
        .store(helper, Release);
}

pub(super) unsafe extern "C" fn pid(process: *const c_void) -> u64 {
    // SAFETY: the module presents a process token borrowed for the current call.
    unsafe { &*process.cast::<Process>() }.id
}
