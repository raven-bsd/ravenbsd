// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Synchronous context-switch probes for the authenticated C engine.

use core::{
    ptr,
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
};

use raven_module::ModuleSchedProbe;

use crate::sched::thread::Thread;

static ON_CPU: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static OFF_CPU: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

pub(super) extern "C" fn hook(on_cpu: bool, probe: Option<ModuleSchedProbe>) {
    let slot = if on_cpu { &ON_CPU } else { &OFF_CPU };
    slot.store(
        probe.map_or(ptr::null_mut(), |probe| probe as *mut ()),
        Ordering::SeqCst,
    );
}

pub(crate) fn off_cpu(next: &Thread) {
    fire(&OFF_CPU, u64::from(next.tid), next.process.id);
}

pub(crate) fn on_cpu() {
    fire(&ON_CPU, 0, 0);
}

#[inline]
fn fire(slot: &AtomicPtr<()>, next_tid: u64, next_pid: u64) {
    if slot.load(Ordering::Relaxed).is_null() {
        return;
    }
    // Both scheduler call sites already have interrupts masked. Count readers
    // before acquiring a hook, so module release can wait before unmapping it.
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    let probe = slot.load(Ordering::SeqCst);
    if !probe.is_null() {
        // SAFETY: hook() installs this ABI and ACTIVE pins the module mapping.
        unsafe {
            let probe: ModuleSchedProbe = core::mem::transmute(probe);
            probe(next_tid, next_pid);
        }
    }
    ACTIVE.fetch_sub(1, Ordering::SeqCst);
}

pub(super) fn clear() {
    hook(false, None);
    hook(true, None);
    let deadline = crate::time::now_ns().saturating_add(1_000_000_000);
    while ACTIVE.load(Ordering::SeqCst) != 0 {
        assert!(
            crate::time::now_ns() < deadline,
            "module scheduler hook did not drain"
        );
        core::hint::spin_loop();
    }
}
