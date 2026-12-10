// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! A target global allocator for the `alloc`-backed C52 views.
//!
//! The loader's own objects use `ldalloc`; the `raven-libc-elf` views allocate through the
//! global allocator. A fixed pool cannot cover large shared objects such as `libcrypto`, so
//! this is a page-mapped bump allocator: it maps anonymous RW pages from the kernel when the
//! current chunk is full. The loader never frees its views, so `dealloc` is a no-op; the pages
//! are reclaimed when the process exits.

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::raw::sys;

/// `Handle::NONE` is the anonymous-object marker in `MAP`.
const NONE: usize = u32::MAX as usize;
/// `Handle::SELF_PROC` is zero in the Raven ABI.
const SELF: usize = 0;
/// `MAP`/`PROTECT` read protection.
const PROT_READ: usize = 1;
/// `MAP`/`PROTECT` write protection.
const PROT_WRITE: usize = 2;
/// The kernel page size.
const PAGE: usize = 4096;
/// The minimum anonymous chunk.
const CHUNK: usize = 1 << 20;

/// Serialises the bump state and the map syscall.
static LOCK: AtomicBool = AtomicBool::new(false);
/// The base of the current chunk.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Bytes handed out from the current chunk.
static USED: AtomicUsize = AtomicUsize::new(0);
/// Bytes available in the current chunk.
static CAP: AtomicUsize = AtomicUsize::new(0);

fn lock() {
    while LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

fn unlock() {
    LOCK.store(false, Ordering::Release);
}

fn round_up(value: usize, align: usize) -> Option<usize> {
    value.checked_add(align - 1).map(|value| value & !(align - 1))
}

fn map_chunk(len: usize) -> *mut u8 {
    // SAFETY: the arguments are the anonymous RW `MAP` form; the kernel validates the length
    // and picks a free address because `addr` is a zero hint and `MAP_FIXED` is clear.
    let address = unsafe {
        sys::syscall6(
            sys::MAP,
            SELF,
            NONE,
            0,
            0,
            len,
            PROT_READ | PROT_WRITE,
        )
    };
    if address <= 0 {
        core::ptr::null_mut()
    } else {
        address as *mut u8
    }
}

/// The target allocator.
pub struct LdGlobalAlloc;

// SAFETY: every allocation is serialised by `LOCK`, lies inside a mapped anonymous chunk and
// is never reused after free because `dealloc` is the loader's process-lifetime no-op.
unsafe impl GlobalAlloc for LdGlobalAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(16);
        let size = layout.size().max(1);
        lock();
        let used = USED.load(Ordering::Relaxed);
        let capacity = CAP.load(Ordering::Relaxed);
        let start = match round_up(used, align) {
            Some(start) => start,
            None => {
                unlock();
                return core::ptr::null_mut();
            }
        };
        if start
            .checked_add(size)
            .is_some_and(|end| end <= capacity)
        {
            USED.store(start + size, Ordering::Relaxed);
            let base = BASE.load(Ordering::Relaxed);
            unlock();
            // SAFETY: `base + start` is inside the current chunk and covers `size` bytes.
            return unsafe { (base as *mut u8).add(start) };
        }
        let need = match size.checked_add(align) {
            Some(need) => need,
            None => {
                unlock();
                return core::ptr::null_mut();
            }
        };
        let len = match round_up(need.max(CHUNK), PAGE) {
            Some(len) => len,
            None => {
                unlock();
                return core::ptr::null_mut();
            }
        };
        let raw = map_chunk(len);
        if raw.is_null() {
            unlock();
            return core::ptr::null_mut();
        }
        let raw_address = raw as usize;
        let start_address = match round_up(raw_address, align) {
            Some(address) => address,
            None => {
                unlock();
                return core::ptr::null_mut();
            }
        };
        let offset = start_address - raw_address;
        // `len` includes `align` bytes of slack, so the aligned start plus the request fits.
        BASE.store(start_address, Ordering::Relaxed);
        USED.store(size, Ordering::Relaxed);
        CAP.store(len - offset, Ordering::Relaxed);
        unlock();
        start_address as *mut u8
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOC: LdGlobalAlloc = LdGlobalAlloc;
