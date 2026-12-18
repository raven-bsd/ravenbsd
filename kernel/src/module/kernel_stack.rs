// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded frame-pointer walk for signed modules, restricted to the running kernel stack.

use core::{cell::Cell, ffi::c_int};

use raven_abi::errno::Errno;

use crate::{backtrace, sched};

unsafe extern "C" {
    static __text_start: u8;
    static __text_end: u8;
}

pub(super) unsafe extern "C" fn walk(
    frame: usize,
    skip: usize,
    pcs: *mut usize,
    capacity: usize,
) -> usize {
    if skip >= backtrace::MAX_FRAMES || capacity == 0 {
        return 0;
    }
    let text_start = core::ptr::addr_of!(__text_start) as u64;
    let text_end = core::ptr::addr_of!(__text_end) as u64;
    sched::with_current_thread_nosleep(|thread| {
        let base = thread.kernel_stack_base;
        if base == 0 {
            return 0;
        }
        let top = thread.kernel_stack_top;
        let last = Cell::new(0);
        let read = |address| stack_word(base, top, address);
        let valid = |address: u64| {
            let previous = last.replace(address);
            address > previous && address >= base && address.saturating_add(16) <= top
        };
        let mut written = 0;
        backtrace::walk(frame as u64, read, valid, |depth, _, pc| {
            // A sentinel terminates the next iteration of the shared walker.
            if !(text_start..text_end).contains(&pc)
                && !(super::MODULE_BASE..super::KERNEL_IMAGE_BASE).contains(&pc)
            {
                last.set(u64::MAX);
                return;
            }
            if depth >= skip && written < capacity {
                if !pcs.is_null() {
                    // SAFETY: the module supplies space for `capacity` machine words.
                    unsafe { pcs.add(written).write(pc as usize) };
                }
                written = written.saturating_add(1);
            }
            if written == capacity {
                last.set(u64::MAX);
            }
        });
        written
    })
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn read_word(address: usize, value: *mut u64) -> c_int {
    if value.is_null() {
        return c_int::from(Errno::EINVAL.0);
    }
    let word = sched::with_current_thread_nosleep(|thread| {
        stack_word(
            thread.kernel_stack_base,
            thread.kernel_stack_top,
            address as u64,
        )
    })
    .flatten();
    let Some(word) = word else {
        return c_int::from(Errno::EFAULT.0);
    };
    // SAFETY: the module supplies aligned writable storage for the word.
    unsafe { value.write(word) };
    0
}

fn stack_word(base: u64, top: u64, address: u64) -> Option<u64> {
    if base == 0 || !address.is_multiple_of(8) || address < base || address.checked_add(8)? > top {
        return None;
    }
    // SAFETY: callers hold the scheduler critical section and verified both
    // ends of this aligned word are on the current thread's resident stack.
    unsafe { Some(core::ptr::read_volatile(address as *const u64)) }
}
