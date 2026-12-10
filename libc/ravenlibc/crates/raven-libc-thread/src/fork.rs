// SPDX-License-Identifier: MIT
// Copyright © 2005-2020 Rich Felker, et al.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// RavenBSD: transpiled from musl:src/process/fork.c @ 7813e9119eb5fe681b6750b8a033a0490bca0941
// donor file has no per-file header; covered by musl/COPYRIGHT
//
// Permission is hereby granted, free of charge, to any person obtaining
// a copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to
// permit persons to whom the Software is furnished to do so, subject to
// the following conditions:
//
// The above copyright notice and this permission notice shall be
// included in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
// EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
// IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
// CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
// TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
// SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

//! `fork`, the cooperative lock registry and the child-side repair (H-21, A-thr-9).
//!
//! The registry is a fixed, rank-sorted array of `&'static AtomicI32`. `fork` takes the user
//! prepare handlers, blocks app signals, takes every registered lock in rank order, forks,
//! releases in reverse in the parent, and in the child STORES 0 into every registered word
//! (never unlocks), marks the other TCBs `tid = -1`, sets the thread count to 1, resets the
//! list lock and TLS, and only then runs the child handlers. Without PG-45 `fork` is `ENOSYS`.

use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use crate::kernel::ThreadKernel;
use crate::libc_state::LIBC;
use crate::limits::{ENOSYS, Errno, REGISTRY_MAX};
use crate::raw;
use crate::thread::{atfork, list, sigmask};

static REG_PTR: [AtomicUsize; REGISTRY_MAX] = [const { AtomicUsize::new(0) }; REGISTRY_MAX];
static REG_RANK: [AtomicU8; REGISTRY_MAX] = [const { AtomicU8::new(0) }; REGISTRY_MAX];
static REG_LEN: AtomicUsize = AtomicUsize::new(0);
static REG_LOCK: AtomicBool = AtomicBool::new(false);

/// The signal mask saved by the ordinary [`fork_prepare`] and restored by its epilogues.
///
/// The ordinary path holds the atfork handler-list lock from `fork_prepare` until its parent or
/// child epilogue, so exactly one ordinary invocation is in flight and this slot belongs to it.
static FORK_OLD_MASK: AtomicU64 = AtomicU64::new(0);
/// Whether the ordinary [`fork_prepare`] took the cooperative locks and the thread-list lock.
static FORK_MULTI: AtomicBool = AtomicBool::new(false);
/// The signal mask saved by [`fork_prepare_raw`], restored by the raw parent and child epilogues.
///
/// The raw path never writes the two ordinary slots above: a `_Fork` overlapping an ordinary
/// fork cannot clear its multi-thread flag or overwrite its saved mask (LC-27).
static FORK_RAW_OLD_MASK: AtomicU64 = AtomicU64::new(0);

fn registry_lock() {
    while REG_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

fn registry_unlock() {
    REG_LOCK.store(false, Ordering::Release);
}

/// Register a lock with its section 4.7 rank (1..9).
pub fn register_lock(lock: &'static AtomicI32, rank: u8) {
    registry_lock();
    let length = REG_LEN.load(Ordering::Acquire);
    if length < REGISTRY_MAX {
        let mut index = length;
        let mut insert_at = length;
        while index > 0 {
            index -= 1;
            let other = REG_RANK
                .get(index)
                .map_or(0, |slot| slot.load(Ordering::Acquire));
            if other <= rank {
                insert_at = index + 1;
                break;
            }
            insert_at = index;
        }
        let mut cursor = length;
        while cursor > insert_at {
            if let (Some(ptr_dst), Some(ptr_src), Some(rank_dst), Some(rank_src)) = (
                REG_PTR.get(cursor),
                REG_PTR.get(cursor - 1),
                REG_RANK.get(cursor),
                REG_RANK.get(cursor - 1),
            ) {
                ptr_dst.store(ptr_src.load(Ordering::Acquire), Ordering::Release);
                rank_dst.store(rank_src.load(Ordering::Acquire), Ordering::Release);
            }
            cursor -= 1;
        }
        if let (Some(ptr), Some(rank_slot)) = (REG_PTR.get(insert_at), REG_RANK.get(insert_at)) {
            ptr.store(lock as *const AtomicI32 as usize, Ordering::Release);
            rank_slot.store(rank, Ordering::Release);
        }
        REG_LEN.store(length + 1, Ordering::Release);
    }
    registry_unlock();
}

/// Clear the registry (startup and each serialised host test).
pub fn reset_registry() {
    REG_LEN.store(0, Ordering::Release);
    REG_LOCK.store(false, Ordering::Release);
}

/// Number of registered locks.
#[must_use]
pub fn registry_len() -> usize {
    REG_LEN.load(Ordering::Acquire)
}

fn registered(index: usize) -> Option<&'static AtomicI32> {
    let address = REG_PTR.get(index)?.load(Ordering::Acquire);
    if address == 0 {
        None
    } else {
        Some(raw::atomic_i32_static(address))
    }
}

fn take_locks<K: ThreadKernel>(kernel: &K) {
    for index in 0..registry_len() {
        if let Some(word) = registered(index) {
            crate::sync::lock::lock(kernel, word);
        }
    }
}

fn store_zero_all() {
    for index in 0..registry_len() {
        if let Some(word) = registered(index) {
            word.store(0, Ordering::Release);
        }
    }
}

fn release_locks<K: ThreadKernel>(kernel: &K) {
    let mut index = registry_len();
    while index > 0 {
        index -= 1;
        if let Some(word) = registered(index) {
            crate::sync::lock::unlock(kernel, word);
        }
    }
}

/// `fork` (the full sequence).
///
/// # Errors
///
/// `ENOSYS` without PG-45 and the kernel's fork error.
pub fn fork<K: ThreadKernel>(kernel: &K) -> Result<i32, Errno> {
    if !kernel.caps().proc_fork {
        return Err(ENOSYS);
    }
    fork_prepare(kernel);
    match kernel.fork_process() {
        Ok(0) => {
            fork_child(kernel);
            fork_child_after(kernel);
            Ok(0)
        }
        Ok(pid) => {
            fork_parent(kernel);
            Ok(pid)
        }
        Err(error) => {
            fork_parent(kernel);
            Err(error)
        }
    }
}

/// `_Fork`: fork without the user handlers.
///
/// The raw path takes no atfork handler lock and no cooperative lock, so it is usable from an
/// asynchronous signal handler whose interrupted thread may own one of them.
///
/// # Errors
///
/// `ENOSYS` without PG-45 and the kernel's fork error.
pub fn fork_raw<K: ThreadKernel>(kernel: &K) -> Result<i32, Errno> {
    if !kernel.caps().proc_fork {
        return Err(ENOSYS);
    }
    fork_prepare_raw(kernel);
    match kernel.fork_process() {
        Ok(0) => {
            fork_child(kernel);
            fork_child_after_raw(kernel);
            Ok(0)
        }
        Ok(pid) => {
            fork_parent_raw(kernel);
            Ok(pid)
        }
        Err(error) => {
            fork_parent_raw(kernel);
            Err(error)
        }
    }
}

#[cfg(test)]
#[path = "fork_ut.rs"]
mod tests;

/// The `fork` prologue the exported assembly entry calls before `PROC_FORK`.
///
/// Takes the handler-list lock, runs the prepare handlers in reverse order, blocks application
/// signals and, in a multi-threaded process, takes the registered locks and the thread-list
/// lock. The saved mask and threading state live in statics because the child resumes through
/// the architecture thunk instead of returning through this stack frame.
pub fn fork_prepare<K: ThreadKernel>(kernel: &K) {
    fork_prepare_impl(kernel, true);
}

/// The raw `_Fork` prologue: block application signals only.
///
/// FreeBSD `_Fork` returns from `__sys_fork` without entering the libc atfork sequence; the raw
/// path here likewise takes no handler lock and no cooperative lock, so it cannot wait for a
/// thread that owned one when a signal interrupted it.
pub fn fork_prepare_raw<K: ThreadKernel>(kernel: &K) {
    fork_prepare_impl(kernel, false);
}

fn fork_prepare_impl<K: ThreadKernel>(kernel: &K, handlers: bool) {
    if handlers {
        atfork::lock_handlers(kernel);
        atfork::run_prepare();
    }
    let old_mask = sigmask::block_app_sigs(kernel);
    if handlers {
        let multi = LIBC.threads() > 1;
        FORK_OLD_MASK.store(old_mask, Ordering::Release);
        FORK_MULTI.store(multi, Ordering::Release);
        if multi {
            take_locks(kernel);
            list::lock(kernel);
        }
    } else {
        FORK_RAW_OLD_MASK.store(old_mask, Ordering::Release);
    }
}

/// The parent-side `fork` epilogue, also used when the fork attempt fails.
///
/// Releases the locks in reverse order, restores the signal mask, runs the parent handlers in
/// registration order and releases the handler-list lock.
pub fn fork_parent<K: ThreadKernel>(kernel: &K) {
    fork_parent_impl(kernel, true);
}

/// The raw `_Fork` parent epilogue: releases the locks and mask with no parent handlers.
pub fn fork_parent_raw<K: ThreadKernel>(kernel: &K) {
    fork_parent_impl(kernel, false);
}

fn fork_parent_impl<K: ThreadKernel>(kernel: &K, handlers: bool) {
    if handlers {
        if FORK_MULTI.load(Ordering::Acquire) {
            list::unlock(kernel);
            release_locks(kernel);
        }
        sigmask::restore_sigs(kernel, FORK_OLD_MASK.load(Ordering::Acquire));
        atfork::run_after(false);
        atfork::unlock_handlers(kernel);
    } else {
        sigmask::restore_sigs(kernel, FORK_RAW_OLD_MASK.load(Ordering::Acquire));
    }
}

/// Repair the child's thread bookkeeping before its atfork child handlers run.
///
/// Stores 0 into every registered word (never unlocks), forgets the other TCBs, resets the list
/// lock, sets the thread count to 1, clears the multi-threaded flag, assigns the surviving
/// thread a tid and resets TLS. The caller runs [`fork_child_after`] after the platform-specific
/// child resets (signals, event queue, sockets) so the handlers observe repaired state.
pub fn fork_child<K: ThreadKernel>(kernel: &K) {
    let self_thread = crate::thread::current_pthread(kernel);
    let self_address = self_thread as *const raven_libc_tls::Pthread as usize;
    let mut current = raw::next_thread(self_thread);
    while current as *const raven_libc_tls::Pthread as usize != self_address {
        current.tid.store(-1, Ordering::Release);
        current = raw::next_thread(current);
    }
    raw::set_links(self_thread, self_address, self_address);
    store_zero_all();
    list::reset_for_fork_child();
    LIBC.set_threads(1);
    LIBC.set_need_locks(0);
    self_thread.tid.store(LIBC.next_tid(), Ordering::Release);
    crate::tls_access::reset_tls(kernel);
}

/// The child-side `fork` epilogue: child handlers in registration order, then the handler-list
/// lock release and the saved signal mask.
pub fn fork_child_after<K: ThreadKernel>(kernel: &K) {
    fork_child_after_impl(kernel, true);
}

/// The raw `_Fork` child epilogue: releases the handler lock and restores the mask with no
/// child handlers.
pub fn fork_child_after_raw<K: ThreadKernel>(kernel: &K) {
    fork_child_after_impl(kernel, false);
}

fn fork_child_after_impl<K: ThreadKernel>(kernel: &K, handlers: bool) {
    if handlers {
        atfork::run_after(true);
        atfork::unlock_handlers(kernel);
        sigmask::restore_sigs(kernel, FORK_OLD_MASK.load(Ordering::Acquire));
    } else {
        sigmask::restore_sigs(kernel, FORK_RAW_OLD_MASK.load(Ordering::Acquire));
    }
}
