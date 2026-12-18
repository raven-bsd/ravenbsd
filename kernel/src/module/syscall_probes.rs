// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Synchronous native syscall probes for the authenticated C engine.

use core::{
    ffi::c_int,
    ptr,
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
};

use raven_abi::{errno::Errno, syscall::Syscall};
use raven_module::{ModuleSyscallEvent, ModuleSyscallName, ModuleSyscallProbe};

use crate::{sync, syscall::SyscallFrame};

static ENTRY: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static RETURN: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

pub(super) unsafe extern "C" fn name(index: usize, out: *mut ModuleSyscallName) -> c_int {
    if out.is_null() {
        return c_int::from(Errno::EINVAL.0);
    }
    let Some(&call) = Syscall::ALL.get(index) else {
        return c_int::from(Errno::ENOENT.0);
    };
    let name = call.name();
    // SAFETY: the module supplies aligned output storage, and the name has static lifetime.
    unsafe {
        out.write(ModuleSyscallName {
            number: call as u64,
            name: name.as_ptr(),
            length: name.len(),
        });
    }
    0
}

pub(super) extern "C" fn hook(returning: bool, probe: Option<ModuleSyscallProbe>) {
    let slot = if returning { &RETURN } else { &ENTRY };
    slot.store(
        probe.map_or(ptr::null_mut(), |probe| probe as *mut ()),
        Ordering::SeqCst,
    );
}

pub(crate) fn entry(frame: &SyscallFrame) {
    fire(&ENTRY, frame, 0, 0);
}

pub(crate) fn returned(frame: &SyscallFrame, result: &Result<usize, Errno>) {
    match *result {
        Ok(value) => fire(&RETURN, frame, value as i64, 0),
        Err(error) => fire(&RETURN, frame, error.to_ret() as i64, u32::from(error.0)),
    }
}

fn fire(slot: &AtomicPtr<()>, frame: &SyscallFrame, result: i64, error: u32) {
    if slot.load(Ordering::Relaxed).is_null() {
        return;
    }
    let _masked = sync::critical();
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    let hook = slot.load(Ordering::SeqCst);
    if !hook.is_null() {
        let event = ModuleSyscallEvent {
            number: frame.rax,
            arguments: [
                frame.rdi, frame.rsi, frame.rdx, frame.r10, frame.r8, frame.r9,
            ],
            result,
            error,
        };
        // SAFETY: an installed pointer has this ABI. The active count pins it
        // against loader teardown, and the event lives for the masked call.
        unsafe {
            let hook: ModuleSyscallProbe = core::mem::transmute(hook);
            hook(&event);
        }
    }
    ACTIVE.fetch_sub(1, Ordering::SeqCst);
}

pub(super) fn clear() {
    hook(false, None);
    hook(true, None);
    // Sequential consistency ensures any reader that could still see a hook
    // incremented ACTIVE before the slot was cleared. A later reader sees NULL.
    let deadline = crate::time::now_ns().saturating_add(1_000_000_000);
    while ACTIVE.load(Ordering::SeqCst) != 0 {
        assert!(
            crate::time::now_ns() < deadline,
            "module syscall hook did not drain"
        );
        core::hint::spin_loop();
    }
}
