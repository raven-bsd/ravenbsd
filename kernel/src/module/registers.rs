// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Scoped register snapshots for the signed module ABI.

use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use raven_abi::errno::Errno;

#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::vectors::TrapFrame;
#[cfg(target_arch = "x86_64")]
use crate::arch::x86_64::trapframe::TrapFrame;
use crate::sched;

/// A provider's explicit frame and the interrupted user's frame are independent.
#[derive(Clone, Copy)]
pub(crate) enum FrameBank {
    User,
    Probe,
}

pub(crate) struct FrameSlots {
    user: AtomicPtr<TrapFrame>,
    probe: AtomicPtr<TrapFrame>,
}

impl FrameSlots {
    pub(crate) const fn new() -> Self {
        Self {
            user: AtomicPtr::new(ptr::null_mut()),
            probe: AtomicPtr::new(ptr::null_mut()),
        }
    }

    fn slot(&self, bank: FrameBank) -> &AtomicPtr<TrapFrame> {
        match bank {
            FrameBank::User => &self.user,
            FrameBank::Probe => &self.probe,
        }
    }
}

/// Keep an immutable register snapshot published until the current scope ends.
/// The slot follows this thread across blocking syscalls and CPU migration.
struct FrameScope<'a> {
    bank: FrameBank,
    previous: Option<*mut TrapFrame>,
    _frame: &'a TrapFrame,
}

impl Drop for FrameScope<'_> {
    fn drop(&mut self) {
        if let Some(previous) = self.previous {
            let restored = sched::with_current_thread_nosleep(|thread| {
                thread
                    .module_registers
                    .slot(self.bank)
                    .store(previous, Ordering::Release);
            });
            debug_assert!(restored.is_some(), "unchanged register scope owner");
        }
    }
}

/// Publish a frame for the call, restoring any outer frame before the borrow ends.
pub(crate) fn with_frame<T>(bank: FrameBank, frame: &TrapFrame, action: impl FnOnce() -> T) -> T {
    let previous = sched::with_current_thread_nosleep(|thread| {
        thread
            .module_registers
            .slot(bank)
            .swap(ptr::from_ref(frame).cast_mut(), Ordering::AcqRel)
    });
    let _scope = FrameScope {
        bank,
        previous,
        _frame: frame,
    };
    action()
}

/// Keep the syscall-entry snapshot immutable while the handler edits its return frame.
pub(crate) fn with_user_frame<T>(
    frame: &mut TrapFrame,
    action: impl FnOnce(&mut TrapFrame) -> T,
) -> T {
    let entry = *frame;
    with_frame(FrameBank::User, &entry, || action(frame))
}

pub(super) unsafe extern "C" fn current_register(user: bool, index: u32, value: *mut u64) -> c_int {
    if value.is_null() {
        return c_int::from(Errno::EINVAL.0);
    }
    let bank = if user {
        FrameBank::User
    } else {
        FrameBank::Probe
    };
    let result = sched::with_current_thread_nosleep(|thread| {
        let frame = thread.module_registers.slot(bank).load(Ordering::Acquire);
        // SAFETY: this thread publishes a borrowed immutable frame before the read, and the
        // scheduler holds it on this CPU until the closure ends. An empty slot is null.
        let frame = unsafe { frame.as_ref() }.ok_or(Errno::ENOENT)?;
        read_register(frame, index).ok_or(Errno::EINVAL)
    })
    .unwrap_or(Err(Errno::ENOENT));
    match result {
        Ok(register) => {
            // SAFETY: the module supplies writable, aligned storage for one scalar.
            unsafe { value.write(register) };
            0
        }
        Err(error) => c_int::from(error.0),
    }
}

#[cfg(target_arch = "aarch64")]
fn read_register(frame: &TrapFrame, index: u32) -> Option<u64> {
    match index {
        31 => Some(frame.sp),
        32 => Some(frame.elr),
        _ => frame.x.get(index as usize).copied(),
    }
}

#[cfg(target_arch = "x86_64")]
fn read_register(frame: &TrapFrame, index: u32) -> Option<u64> {
    // AMD64 DTrace regset order, independent of the kernel's stack layout.
    // DS, ES, FS, GS, and their bases are not part of this frame.
    let register = match index {
        0 => frame.r15,
        1 => frame.r14,
        2 => frame.r13,
        3 => frame.r12,
        4 => frame.r11,
        5 => frame.r10,
        6 => frame.r9,
        7 => frame.r8,
        8 => frame.rdi,
        9 => frame.rsi,
        10 => frame.rbp,
        11 => frame.rbx,
        12 => frame.rdx,
        13 => frame.rcx,
        14 => frame.rax,
        15 => frame.vector,
        18 => frame.error_code,
        21 => frame.rip,
        22 => frame.cs,
        23 => frame.rflags,
        24 => frame.rsp,
        25 => frame.ss,
        _ => return None,
    };
    Some(register)
}
