// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Test-boot watermark of the stack writes made during one returning syscall.
//! The caller's stack includes synchronous faults, normal IRQs and the wait
//! and resume paths. x86's exceptional NMI, double-fault and machine-check
//! IST stacks are separate and do not service ordinary exec faults or IRQs.

use core::sync::atomic::{AtomicU8, Ordering};

pub(crate) const WATERMARK: u64 = 0xb539_a163_4ce7_820d;

fn enabled() -> bool {
    static ENABLED: AtomicU8 = AtomicU8::new(0);
    match ENABLED.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::process::cmdline_has("e06-stack");
            ENABLED.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Called before the architecture stub paints the inactive part of the stack.
#[unsafe(no_mangle)]
extern "C" fn e06_stack_base(frame: u64, top: u64) -> u64 {
    if !enabled() {
        return 0;
    }
    crate::sched::with_current_thread_nosleep(|thread| {
        let start = thread
            .kernel_stack_base
            .saturating_add(raven_abi::PAGE_SIZE as u64);
        // SP_EL1 can retain the thread-entry frames above an EL0 exception.
        // Paint only below this trap frame; include those frames in the sample.
        if thread.user
            && thread.kernel_stack_base != 0
            && start < frame
            && frame < top
            && top <= thread.kernel_stack_top
        {
            start
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// Called after dispatch and user-return work. The stub paints and scans without
/// using the measured part of the stack. Logging happens after that scan.
#[unsafe(no_mangle)]
extern "C" fn e06_stack_sample(base: u64, first_write: u64, entry_sp: u64, result: i64) {
    let identity = crate::sched::with_current_thread_nosleep(|thread| {
        (thread.process.id, thread.id, thread.kernel_stack_top)
    });
    if let Some((pid, tid, top)) = identity
        && base <= first_write
        && first_write <= entry_sp
        && entry_sp <= top
    {
        let capacity = top.saturating_sub(base);
        let used = top.saturating_sub(first_write);
        let margin = first_write.saturating_sub(base);
        crate::log::marker_line(format_args!(
            "e06-stack: pid={pid} tid={tid} result={result} capacity={capacity} high_water={used} margin={margin}"
        ));
    }
}
