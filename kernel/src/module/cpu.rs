// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::ffi::{c_int, c_void};

use raven_abi::errno::Errno;

use crate::sync::Mutex;

// Keep the opaque storage in raven_module.h large and aligned enough.
const _: () = {
    assert!(size_of::<Mutex<()>>() <= size_of::<u64>());
    assert!(align_of::<Mutex<()>>() <= align_of::<u64>());
};

pub(super) extern "C" fn current_cpu() -> u32 {
    crate::sched::smp::percpu::this_cpu() as u32
}

pub(super) extern "C" fn online_cpus() -> u32 {
    crate::sched::smp::online_cpus() as u32
}

pub(super) unsafe extern "C" fn mutex_init(storage: *mut c_void) {
    // SAFETY: the module supplies exclusive, aligned storage for a new mutex.
    unsafe {
        let mutex = storage.cast::<Mutex<()>>();
        mutex.write(Mutex::new(()));
        (*mutex).init_for_module();
    }
}

pub(super) unsafe extern "C" fn mutex_destroy(storage: *mut c_void) {
    let mutex = storage.cast::<Mutex<()>>();
    // SAFETY: the module has quiesced the mutex's users and owns the storage.
    unsafe {
        assert!((*mutex).owner().is_none(), "destroying a held module mutex");
        (*mutex).destroy_for_module();
        mutex.drop_in_place();
    }
}

pub(super) unsafe extern "C" fn mutex_enter(storage: *mut c_void) {
    // SAFETY: the module keeps the initialized mutex live and at a stable address.
    let mutex = unsafe { &*storage.cast::<Mutex<()>>() };
    assert!(!mutex.owned_by_current_thread(), "recursive module mutex");
    // C owns the lock until the matching mutex_exit call on this thread.
    core::mem::forget(mutex.lock());
}

pub(super) unsafe extern "C" fn mutex_exit(storage: *mut c_void) {
    // SAFETY: the module supplies a live mutex with an outstanding acquisition.
    unsafe { &*storage.cast::<Mutex<()>>() }.unlock_for_module();
}

pub(super) unsafe extern "C" fn mutex_owned(storage: *const c_void) -> c_int {
    // SAFETY: the module supplies a live mutex.
    c_int::from(unsafe { &*storage.cast::<Mutex<()>>() }.owned_by_current_thread())
}

pub(super) unsafe extern "C" fn mutex_owner(
    storage: *const c_void,
    out: *mut *const c_void,
) -> c_int {
    if storage.is_null() || out.is_null() {
        return c_int::from(Errno::EINVAL.0);
    }
    // SAFETY: the module supplies a known live mutex, kept stable through the call.
    let mutex = unsafe { &*storage.cast::<Mutex<()>>() };
    match mutex.try_owner_address() {
        Ok(owner) => {
            // SAFETY: the module supplies a writable pointer-sized output.
            unsafe { out.write(owner.cast()) };
            0
        }
        Err(error) => c_int::from(error.0),
    }
}
