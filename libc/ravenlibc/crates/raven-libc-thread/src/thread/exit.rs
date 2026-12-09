// SPDX-License-Identifier: MIT
// Copyright © 2005-2020 Rich Felker, et al.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// RavenBSD: transpiled from musl:src/thread/pthread_create.c (__pthread_exit, :54-173) @ 7813e9119eb5fe681b6750b8a033a0490bca0941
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

//! `pthread_exit`.
//!
//! Order matters and is the donor's: cleanup handlers, TSD destructors, `killlock`, the list
//! lock, `tid = 0` before the unlink, the user-space robust list, the detach-state decision, the
//! unlink, and then the last user stores. `exit_word = 1` (Release) and the joiner wake are the
//! last stores before the kernel call; after it nothing touches the stack (T-thr-3, A-thr-7).

use core::sync::atomic::Ordering;

use crate::kernel::ThreadKernel;
use crate::libc_state::LIBC;
use crate::limits::{EAGAIN, Errno};
use crate::raw;
use crate::sched_point;
use crate::thread::{list, stack, tsd};

/// The loader's release header before every dynamic TLS block it maps:
/// `{ magic, mapping base, mapping size }` in three words.
const TLS_HEADER_BYTES: usize = 3 * core::mem::size_of::<usize>();
/// Kept in step with `ld/src/raw/exports.rs::TLS_MAGIC`.
const TLS_MAGIC: usize = 0x524c_544c_5300_0001;
const PAGE: usize = 4096;

/// Release one loader mapping when `object` is outside the thread's own mapping.
fn release_loader_mapping<K: ThreadKernel>(kernel: &K, object: usize, start: usize, end: usize) {
    if object < TLS_HEADER_BYTES || (object >= start && object < end) {
        return;
    }
    let header = object.wrapping_sub(TLS_HEADER_BYTES);
    let magic = raw::read_usize(header);
    let base = raw::read_usize(header.wrapping_add(8));
    let total = raw::read_usize(header.wrapping_add(16));
    if magic != TLS_MAGIC || base == 0 || total == 0 || total & (PAGE - 1) != 0 {
        return;
    }
    if object < base || object >= base.saturating_add(total) {
        return;
    }
    let _ = kernel.unmap(base, total);
}

/// Release the dynamic TLS blocks and DTV a thread created through `__tls_get_addr`.
///
/// FreeBSD `rtld.c::free_tls` frees every DTV slot outside the thread's static TLS range and then
/// the DTV. Raven's DTV and blocks carry the loader's release header; static entries point inside
/// the thread mapping, which the stack owner releases separately.
pub fn release_dynamic_tls<K: ThreadKernel>(kernel: &K, pthread: &raven_libc_tls::Pthread) {
    if pthread.map_base == 0 || pthread.map_size == 0 {
        return;
    }
    let start = pthread.map_base;
    let end = start.saturating_add(pthread.map_size);
    let dtv = pthread.dtv.load(Ordering::Acquire) as usize;
    if dtv == 0 {
        return;
    }
    let count = raw::dtv_ref(dtv).count();
    for module in 1..=count {
        let entry =
            raw::read_usize(dtv.wrapping_add(module.wrapping_mul(core::mem::size_of::<usize>())));
        if entry != 0 {
            release_loader_mapping(kernel, entry, start, end);
        }
    }
    release_loader_mapping(kernel, dtv, start, end);
    raw::install_dtv_pointer(pthread, core::ptr::null_mut());
}

/// `pthread_exit`.
pub fn exit<K: ThreadKernel>(kernel: &K, result: usize) -> ! {
    sched_point!(kernel, "exit_enter");
    let self_pthread = crate::thread::current_pthread_mut(kernel);
    let tcb = self_pthread as *const raven_libc_tls::Pthread as usize;
    self_pthread.result = result;
    self_pthread.sigmask.store(u64::MAX, Ordering::Release);
    // Disable cancellation and asynchronous cancellation.
    self_pthread
        .cancel
        .fetch_and(!(crate::limits::CANCEL_ENABLE), Ordering::AcqRel);
    crate::thread::cancel::run_cleanup(kernel);
    tsd::run_dtors(kernel);
    release_dynamic_tls(kernel, self_pthread);
    crate::sync::lock::lock(kernel, &self_pthread.killlock);
    list::lock(kernel);
    if core::ptr::eq(raw::next_thread(self_pthread), self_pthread) {
        list::unlock(kernel);
        crate::sync::lock::unlock(kernel, &self_pthread.killlock);
        raw::run_exit_hook(0);
    }
    let state = self_pthread.swap_detach_state(raven_libc_tls::tcb::DT_EXITING, Ordering::AcqRel);
    self_pthread.tid.store(0, Ordering::Release);
    crate::sync::lock::unlock(kernel, &self_pthread.killlock);
    if !kernel.caps().robust {
        process_robust_list(kernel, self_pthread);
    }
    list::unlink(self_pthread);
    LIBC.remove_thread();
    list::unlock(kernel);
    sched_point!(kernel, "exit_after_unlink");
    if state == raven_libc_tls::tcb::DT_DETACHED && self_pthread.map_base != 0 {
        self_pthread.sigmask.store(u64::MAX, Ordering::Release);
        if kernel.caps().exit_ex {
            kernel.exit_ex(
                0,
                tcb + core::mem::offset_of!(raven_libc_tls::Pthread, tid),
                self_pthread.map_base,
                self_pthread.map_size,
            );
        }
        if stack::push_zombie(self_pthread.map_base, self_pthread.map_size, tcb).is_err() {
            // The zombie cap is the documented leak bound; the stack stays mapped and the
            // process continues.
            let _ = EAGAIN;
        }
    }
    self_pthread.exit_word.store(1, Ordering::Release);
    kernel.futex_wake(raw::as_u32(&self_pthread.exit_word), u32::MAX);
    self_pthread.sigmask.store(u64::MAX, Ordering::Release);
    sched_point!(kernel, "exit_before_kernel");
    kernel.exit(0)
}

/// Walk the user-space robust list, marking each held mutex `OWNER_DIED`.
fn process_robust_list<K: ThreadKernel>(_kernel: &K, self_pthread: &raven_libc_tls::Pthread) {
    let head = raw::robust_head_addr(self_pthread);
    let mut node = raw::robust_head(self_pthread);
    while node != 0 && node != head {
        let next = raw::read_usize(node);
        let lock_address = node.wrapping_sub(32).wrapping_add(4);
        let waiters_address = node.wrapping_sub(32).wrapping_add(8);
        let waiters = raw::read_u32(waiters_address);
        let continuation = raw::read_u32(lock_address) as i32;
        raw::write_u32(lock_address, crate::limits::OWNER_DIED);
        raw::set_robust_pending(self_pthread, node);
        raw::set_robust_head(self_pthread, next);
        raw::set_robust_pending(self_pthread, 0);
        if continuation < 0 || waiters != 0 {
            _kernel.futex_wake(raw::atomic_u32_at(lock_address), 1);
        }
        node = next;
    }
}

/// `pthread_exit` used by the C11 `thrd_exit` path.
pub fn thrd_exit<K: ThreadKernel>(kernel: &K, result: i32) -> ! {
    exit(kernel, result as isize as usize)
}

/// A convenience alias for `pthread_exit`.
pub fn exit_with_code<K: ThreadKernel>(kernel: &K, code: i32) -> ! {
    exit(kernel, code as isize as usize)
}

/// The result value of a thread that exited normally (`Errno` is not used by pthreads).
pub type ExitResult = Result<(), Errno>;

#[cfg(test)]
#[path = "exit_ut.rs"]
mod tests;
