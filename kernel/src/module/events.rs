// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use alloc::boxed::Box;
use core::{
    ffi::{c_int, c_void},
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};

use raven_abi::errno::Errno;
use raven_module::{ModuleIdentity, ModuleLoadedFn, ModuleUnloadTryFn};

use super::deferred::wait;
use crate::{sched::wait::WaitQueue, sync::IrqSpinLock};

#[derive(Clone, Copy)]
struct Observer {
    argument: *mut c_void,
    loaded: ModuleLoadedFn,
    unload_try: ModuleUnloadTryFn,
}

// SAFETY: the module agrees to callbacks on kernel threads and retains the
// argument and executable image until the observer is quiesced.
unsafe impl Send for Observer {}

struct Watch {
    observer: Option<Observer>,
    active: usize,
    closing: bool,
    accepting: bool,
}

static WATCH: IrqSpinLock<Watch> = IrqSpinLock::new(Watch {
    observer: None,
    active: 0,
    closing: false,
    accepting: false,
});
static QUIESCENT: WaitQueue = WaitQueue::new();
static BOOT_FILE: AtomicPtr<ModuleIdentity> = AtomicPtr::new(ptr::null_mut());

pub(super) extern "C" fn watch(
    argument: *mut c_void,
    loaded: ModuleLoadedFn,
    unload_try: ModuleUnloadTryFn,
) -> c_int {
    let mut watch = WATCH.lock();
    if !watch.accepting {
        return c_int::from(Errno::ENXIO.0);
    }
    if watch.observer.is_some() || watch.closing {
        return c_int::from(Errno::EBUSY.0);
    }
    watch.observer = Some(Observer {
        argument,
        loaded,
        unload_try,
    });
    0
}

pub(super) extern "C" fn unwatch(argument: *mut c_void) {
    close(Some(argument));
}

fn close(expected: Option<*mut c_void>) {
    let owns_close = {
        let mut watch = WATCH.lock();
        if expected.is_none() {
            watch.accepting = false;
        }
        let Some(observer) = watch.observer else {
            return;
        };
        if expected.is_some_and(|argument| observer.argument != argument) {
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
        watch.observer = None;
        watch.closing = false;
    }
    QUIESCENT.wake(0, 0, usize::MAX);
}

fn publish(event: impl FnOnce(Observer, *mut ModuleIdentity)) {
    let (observer, file) = {
        let mut watch = WATCH.lock();
        if watch.closing || !watch.accepting {
            return;
        }
        let Some(observer) = watch.observer else {
            return;
        };
        let file = BOOT_FILE.load(Ordering::Acquire);
        assert!(!file.is_null(), "module event without a live image");
        watch.active = watch.active.checked_add(1).expect("module event overflow");
        (observer, file)
    };
    event(observer, file);
    let done = {
        let mut watch = WATCH.lock();
        watch.active = watch.active.checked_sub(1).expect("module event underflow");
        watch.active == 0
    };
    if done {
        QUIESCENT.wake(0, 0, usize::MAX);
    }
}

pub(super) fn prepare_boot() {
    WATCH.lock().accepting = true;
}

pub(super) fn publish_boot(name: &'static str) {
    let file = Box::new(ModuleIdentity {
        name: name.as_ptr(),
        name_length: name.len(),
        nenabled: 0,
    });
    assert!(
        BOOT_FILE.load(Ordering::Relaxed).is_null(),
        "only one authenticated boot module is supported"
    );
    BOOT_FILE.store(Box::into_raw(file), Ordering::Release);
    publish(|observer, file| {
        // SAFETY: publish pins the observer and identity until this call returns.
        unsafe { (observer.loaded)(observer.argument, file) };
    });
}

pub(super) fn boot_unload_try() -> c_int {
    let mut error = 0;
    publish(|observer, file| {
        // SAFETY: publish pins the observer and identity. The errno slot is writable.
        unsafe { (observer.unload_try)(observer.argument, file, &mut error) };
    });
    error
}

pub(super) fn clear_boot() {
    close(None);
    let file = BOOT_FILE.swap(ptr::null_mut(), Ordering::AcqRel);
    if !file.is_null() {
        // SAFETY: the observer is quiescent and this is the unique Box pointer
        // published by the serialized boot module lifecycle.
        unsafe { drop(Box::from_raw(file)) };
    }
}
