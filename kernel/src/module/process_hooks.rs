// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Process image lifetime notifications for the signed tracing engine.

use alloc::{boxed::Box, sync::Arc};
use core::{
    ffi::{c_int, c_void},
    ptr,
    sync::atomic::Ordering::{Acquire, Release},
};

use raven_abi::errno::Errno;
use raven_module::ModuleProcessChangeFn;

use super::{deferred::wait, dtrace_device, taskq};
use crate::{process::Process, sched::wait::WaitQueue, sync::IrqSpinLock};

struct Watch {
    accepting: bool,
    callback: Option<ModuleProcessChangeFn>,
    active: usize,
    closing: bool,
    attaching: bool,
}

static WATCH: IrqSpinLock<Watch> = IrqSpinLock::new(Watch {
    accepting: false,
    callback: None,
    active: 0,
    closing: false,
    attaching: false,
});
static QUIESCENT: WaitQueue = WaitQueue::new();
// The watch lifecycle serializes init and destroy. The native taskq worker
// serializes use of this queue's initialized storage.
static mut RETIRE_QUEUE: [u64; 2] = [0; 2];

pub(super) fn prepare() {
    WATCH.lock().accepting = true;
}

pub(super) fn clear() {
    WATCH.lock().accepting = false;
    unwatch();
}

pub(super) extern "C" fn watch(change: ModuleProcessChangeFn) -> c_int {
    {
        let mut watch = WATCH.lock();
        if !watch.accepting {
            return c_int::from(Errno::ENXIO.0);
        }
        if watch.callback.is_some() || watch.closing || watch.attaching {
            return c_int::from(Errno::EBUSY.0);
        }
        watch.attaching = true;
    }
    // SAFETY: this watch owns the aligned storage until unwatch has drained it.
    let error = unsafe { taskq::init((&raw mut RETIRE_QUEUE).cast()) };
    let mut watch = WATCH.lock();
    if error == 0 {
        watch.callback = Some(change);
    }
    watch.attaching = false;
    drop(watch);
    QUIESCENT.wake(0, 0, usize::MAX);
    error
}

pub(super) extern "C" fn unwatch() {
    while WATCH.lock().attaching {
        wait(&QUIESCENT, 0, None, || WATCH.lock().attaching);
    }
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
    // SAFETY: no publisher can enter while closing, and pending work is
    // counted as active from submission through the end of its callback.
    unsafe { taskq::destroy((&raw mut RETIRE_QUEUE).cast()) };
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

pub(crate) fn retire(process: &Arc<Process>) {
    if !process.exiting.load(Acquire) {
        dtrace_device::retire(process.id);
        if !process.module_helper.load(Acquire).is_null() {
            publish(process, ptr::null());
        }
        return;
    }
    if process.module_helper.load(Acquire).is_null() && !dtrace_device::has_sessions(process.id) {
        return;
    }
    let Some(callback) = enter() else {
        return;
    };
    let retired = Box::new((Arc::clone(process), callback));
    // SAFETY: the work owns a process reference and holds the watch active
    // until it has closed the sessions and destroyed helper state.
    let task = unsafe {
        taskq::dispatch(
            (&raw mut RETIRE_QUEUE).cast(),
            1,
            finish_retirement,
            Box::into_raw(retired).cast(),
        )
    };
    assert_ne!(task, 0, "active process watch lost retirement");
}

unsafe extern "C" fn finish_retirement(data: *mut c_void) {
    // SAFETY: dispatch passed this unique Box to the worker.
    let (process, callback) =
        *unsafe { Box::from_raw(data.cast::<(Arc<Process>, ModuleProcessChangeFn)>()) };
    dtrace_device::retire(process.id);
    if !process.module_helper.load(Acquire).is_null() {
        // SAFETY: the active watch and the Arc keep the callback and process live.
        unsafe { callback(ptr::from_ref(process.as_ref()).cast(), ptr::null()) };
    }
    leave();
}

fn publish(process: &Process, child: *const c_void) {
    let Some(callback) = enter() else {
        return;
    };
    // SAFETY: the watch pins the callback until it returns, and the processes are
    // borrowed by the kernel fork, exec or exit path for the duration of this call.
    unsafe { callback(ptr::from_ref(process).cast(), child) };
    leave();
}

fn enter() -> Option<ModuleProcessChangeFn> {
    let mut watch = WATCH.lock();
    if watch.closing || !watch.accepting {
        return None;
    }
    let callback = watch.callback?;
    watch.active = watch
        .active
        .checked_add(1)
        .expect("process callback overflow");
    Some(callback)
}

fn leave() {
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
