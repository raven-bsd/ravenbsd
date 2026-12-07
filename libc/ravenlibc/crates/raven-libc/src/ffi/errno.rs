// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The calling thread's `errno` cell.
//!
//! `__errno_location` and `__error` return this address and every failure path writes it, so the
//! cell belongs to the calling thread. musl `src/errno/__errno_location.c` returns
//! `&__pthread_self()->errno_val`; Raven does the same through the `Pthread::errno_val` field
//! that `raven-libc-tls` addresses from the thread pointer.
//!
//! Before the main thread control block exists (`ld-elf.so.1` and early startup) a process-wide
//! fallback holds the value. `raven-libc-tls` records the first TCB construction; until then the
//! process is single-threaded and the fallback is used. Once a TCB exists every thread resolves
//! its own field, so the fallback never serves a thread with a thread pointer.
//!
//! A host build has no Raven thread pointer. It keeps the fallback unless a slot is installed;
//! the host two-thread test installs a slot that resolves the same [`cell_for`] through a real
//! `Pthread` so this module's exact `ptr`/`get`/`set` path runs on the host.

use core::ffi::c_int;
use core::sync::atomic::{AtomicI32, Ordering};

#[cfg(not(target_os = "none"))]
use core::sync::atomic::AtomicUsize;

use raven_libc_abi::errno::Errno;

/// A function that returns the calling thread's live `errno` cell.
#[cfg(not(target_os = "none"))]
type Slot = unsafe fn() -> *mut c_int;

static FALLBACK: AtomicI32 = AtomicI32::new(0);

#[cfg(not(target_os = "none"))]
static SLOT: AtomicUsize = AtomicUsize::new(0);

/// The `errno` cell for a thread pointer. `tp == 0` selects the startup fallback.
#[inline]
fn cell_for(tp: usize) -> *mut c_int {
    if tp == 0 {
        return FALLBACK.as_ptr().cast::<c_int>();
    }
    raven_libc_tls::errno::errno_location_for(tp)
}

/// The calling thread's `errno` cell.
#[inline]
fn cell() -> *mut c_int {
    #[cfg(target_os = "none")]
    {
        if raven_libc_tls::errno::thread_control_block_ready() {
            return cell_for(raven_libc_sys::tp::thread_pointer() as usize);
        }
        cell_for(0)
    }
    #[cfg(not(target_os = "none"))]
    {
        let slot = SLOT.load(Ordering::Acquire);
        if slot != 0 {
            // SAFETY: `install_slot` stores only a `Slot`, which returns the calling thread's
            // live cell for the lifetime of the process.
            let provider: Slot = unsafe { core::mem::transmute(slot) };
            // SAFETY: the provider contract above returns the calling thread's live cell.
            let pointer = unsafe { provider() };
            if !pointer.is_null() {
                return pointer;
            }
        }
        cell_for(0)
    }
}

/// Install the host build's per-thread cell provider.
///
/// # Safety
///
/// `provider` must return a pointer to a live, writable `i32` belonging to the calling thread for
/// as long as the process runs. It is called on every `errno` access and must not allocate, take
/// locks or call back into libc.
#[cfg(not(target_os = "none"))]
pub(crate) unsafe fn install_slot(provider: Slot) {
    SLOT.store(provider as usize, Ordering::Release);
}

/// Set `errno` from a C-library error number.
pub(crate) fn set(e: Errno) {
    set_raw(i32::from(e.0));
}

/// Set `errno` from a raw positive number.
pub(crate) fn set_raw(value: i32) {
    // SAFETY: `cell` returns the calling thread's live, writable `errno` cell.
    unsafe { *cell() = value };
}

/// Set `errno` from the platform error type.
pub(crate) fn set_platform(e: raven_libc_platform::Errno) {
    set_raw(i32::from(e.0));
}

/// The current `errno` value.
#[must_use]
pub(crate) fn get() -> i32 {
    // SAFETY: `cell` returns the calling thread's live, readable `errno` cell.
    unsafe { *cell() }
}

/// The address of the cell, as `__errno_location` and `__error` return it.
#[must_use]
pub(crate) fn ptr() -> *mut c_int {
    cell()
}

/// The result of `setfsuid` on this kernel: there is no per-process fsuid primitive, so the call
/// refuses and reports the unsupported operation (`u32::MAX`, the unchanged id).
pub(crate) fn setfsuid_unsupported() -> u32 {
    set_raw(raven_libc_abi::errno::ENOSYS);
    u32::MAX
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "errno_ut.rs"]
mod tests;
