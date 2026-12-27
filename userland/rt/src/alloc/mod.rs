// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native runtime allocator: bitmap-indexed mixed-size heap (Policy A).
//!
//! The mixed heap keeps independently owned mappings, boundary-tagged blocks,
//! bitmap-indexed segregated free lists, immediate two-sided coalescing,
//! in-place realloc and dedicated direct mappings for large ordinary requests.
//!
//! The production source maps anonymous memory with `MAP`; host tests use a
//! controlled page source. A single spin lock serializes all state and mapping
//! operations, as required by `GlobalAlloc`'s `&self` methods.

mod bins;
mod block;
mod extent;
mod heap;
mod layout;

use core::alloc::Layout;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use alloc_crate::alloc::GlobalAlloc;
use raven_abi::PAGE_SIZE;
use raven_abi::types::Handle;

pub use extent::UnmapOutcome;

use crate::alloc::layout::round_up;
use heap::{Heap, ReallocStart};

/// A trusted source of page-aligned memory for the allocator.
///
/// # Safety
///
/// This trait is unsafe because the allocator dereferences the returned
/// pointers inside its `GlobalAlloc` implementation on the strength of the
/// implementation's promises. An implementation must uphold all of the
/// following for every call:
///
/// * [`PageSource::map`] returns `None` on failure or a non-null, page-aligned
///   pointer with valid Rust allocation provenance covering the whole `len`
///   mapping. The range must be writable for all `len` bytes and remain valid
///   and at the same address until it is released.
/// * The returned mapping is exclusively owned by the allocator, disjoint from
///   every other live mapping and from any alias, shared mapping or other
///   reference. The allocator may read/write block metadata and payloads
///   anywhere in the range.
/// * `unmap`/`release` act on an exact `(pointer, len)` pair returned by one
///   earlier `map` call, release it exactly once, and never touch allocator
///   memory afterwards. No other code may access or free that range while it
///   is owned by the allocator.
/// * `map`, `unmap` and `release` must not unwind or panic, must not re-enter
///   the allocator (including allocating through it), and must remain valid
///   while the allocator's internal lock is held.
/// * [`PageSource::release`] must report [`UnmapOutcome::Released`] only after
///   the kernel confirmed removal. RavenBSD `UNMAP` may remove a mapping and
///   still return `EAGAIN` while TLB revocation is unconfirmed; such errors and
///   validation failures must not be reported as success. The default
///   `release` delegates to `unmap` and assumes success, so a fallible source
///   must override it.
pub unsafe trait PageSource {
    /// Map at least `len` bytes and return a page-aligned pointer, or `None` on failure.
    fn map(&mut self, len: usize) -> Option<*mut u8>;
    /// Release a mapping previously returned by [`PageSource::map`].
    fn unmap(&mut self, pointer: *mut u8, len: usize);
    /// Release a mapping and report whether the kernel confirmed removal.
    fn release(&mut self, pointer: *mut u8, len: usize) -> UnmapOutcome {
        self.unmap(pointer, len);
        UnmapOutcome::Released
    }
}

/// The production source: anonymous `MAP` memory in the current process.
pub struct SysPageSource;

// SAFETY: `MAP` returns fresh page-aligned anonymous read/write mappings
// exclusively owned by this process, `UNMAP` releases the exact mapping, both
// wrappers are non-reentrant and non-unwinding, and errors are reported as
// `Uncertain` rather than confirmed release.
unsafe impl PageSource for SysPageSource {
    fn map(&mut self, len: usize) -> Option<*mut u8> {
        let len = round_up(len.max(PAGE_SIZE), PAGE_SIZE)?;
        crate::sys::map_anonymous(len)
            .ok()
            .map(|address| address as *mut u8)
    }

    fn unmap(&mut self, pointer: *mut u8, len: usize) {
        let Some(len) = round_up(len.max(PAGE_SIZE), PAGE_SIZE) else {
            return;
        };
        let _ = crate::sys::unmap(Handle::SELF_PROC, pointer as usize, len);
    }

    fn release(&mut self, pointer: *mut u8, len: usize) -> UnmapOutcome {
        let Some(len) = round_up(len.max(PAGE_SIZE), PAGE_SIZE) else {
            return UnmapOutcome::Uncertain;
        };
        match crate::sys::unmap(Handle::SELF_PROC, pointer as usize, len) {
            Ok(()) => UnmapOutcome::Released,
            // RavenBSD can return EAGAIN after removing the mapping while TLB
            // revocation is unconfirmed, and validation errors leave it intact.
            // The caller cannot distinguish them, so every error is uncertain
            // and the mapping must be abandoned, never retried or relinked.
            Err(_) => UnmapOutcome::Uncertain,
        }
    }
}

/// A spin-locked allocator over a [`PageSource`].
pub struct Allocator<S> {
    source: UnsafeCell<S>,
    state: UnsafeCell<Heap>,
    lock: AtomicBool,
}

impl<S> Allocator<S> {
    /// Create an allocator over `source`.
    pub const fn new(source: S) -> Self {
        Self {
            source: UnsafeCell::new(source),
            state: UnsafeCell::new(Heap::new()),
            lock: AtomicBool::new(false),
        }
    }

    fn with_state<R>(&self, function: impl FnOnce(&mut Heap, &mut S) -> R) -> R {
        while self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        // SAFETY: the spin lock gives exclusive access to both cells for this closure.
        let result = unsafe { function(&mut *self.state.get(), &mut *self.source.get()) };
        self.lock.store(false, Ordering::Release);
        result
    }
}

// SAFETY: the spin lock serializes all access to the UnsafeCells; S only needs Send.
unsafe impl<S: Send> Sync for Allocator<S> {}

// SAFETY: `alloc`, `dealloc` and `realloc` honour the `GlobalAlloc` contract through the
// serialized `with_state` access; callers supply valid layouts and live pointers.
unsafe impl<S: PageSource + Send> GlobalAlloc for Allocator<S> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.with_state(|heap, source| heap.alloc(source, layout))
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        self.with_state(|heap, source| heap.dealloc(source, pointer, layout));
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if pointer.is_null() {
            return ptr::null_mut();
        }
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
            return ptr::null_mut();
        };
        match self
            .with_state(|heap, source| heap.realloc_start(source, pointer, layout, new_layout))
        {
            ReallocStart::InPlace(pointer) => pointer,
            ReallocStart::Failed => ptr::null_mut(),
            ReallocStart::Move(replacement) => {
                let copy_len = layout.size().min(new_layout.size());
                if copy_len != 0 {
                    // SAFETY: both allocations are live and disjoint, and the
                    // metadata lock is not held during the payload copy. The
                    // old allocation remains owned and live until the final
                    // locked deallocation below.
                    unsafe { ptr::copy_nonoverlapping(pointer, replacement, copy_len) };
                }
                self.with_state(|heap, source| heap.dealloc(source, pointer, layout));
                replacement
            }
        }
    }
}

/// The process-wide allocator (feature `alloc`). Not built for host tests, which use their own
/// test sources.
#[cfg(not(test))]
#[global_allocator]
static GLOBAL: Allocator<SysPageSource> = Allocator::new(SysPageSource);

#[cfg(test)]
#[path = "alloc_ut.rs"]
mod tests;
