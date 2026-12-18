// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Probe actions post a signal without entering the scheduler or signal queue.
//! The user-return path applies the native process-directed disposition.

use alloc::sync::Arc;
use core::ffi::c_int;
use core::sync::atomic::Ordering::{AcqRel, Acquire};

use raven_abi::errno::Errno;

use crate::process::{signal_bit, status};
use crate::sched::{self, thread::Thread};

const STOP_SIGNALS: u64 = signal_bit(status::SIGSTOP)
    | signal_bit(status::SIGTSTP)
    | signal_bit(status::SIGTTIN)
    | signal_bit(status::SIGTTOU);

pub(super) extern "C" fn post(signo: u64) -> c_int {
    let signo = u32::try_from(signo).unwrap_or(0);
    if signal_bit(signo) == 0 {
        return c_int::from(Errno::EINVAL.0);
    }
    let result = sched::with_current_thread_nosleep(|thread| queue(thread, signo))
        .unwrap_or(Err(Errno::ESRCH));
    result.map_or_else(|error| c_int::from(error.0), |()| 0)
}

pub(super) fn queue(thread: &Thread, signo: u32) -> Result<(), Errno> {
    if !thread.user || thread.process.exiting.load(Acquire) {
        return Err(Errno::ESRCH);
    }
    let bit = signal_bit(signo);
    let superseded = if signo == status::SIGCONT {
        STOP_SIGNALS
    } else if status::is_stop_signal(signo) {
        signal_bit(status::SIGCONT)
    } else {
        0
    };
    // The mailbox coalesces repeated standard signals and cancels opposing
    // job-control signals before the current thread reaches its return frame.
    let _ = thread
        .module_signals
        .fetch_update(AcqRel, Acquire, |pending| {
            Some((pending & !superseded) | bit)
        });
    Ok(())
}

pub(crate) fn pending_current() -> bool {
    sched::with_current_thread_nosleep(|thread| thread.module_signals.load(Acquire) != 0)
        .unwrap_or(false)
}

pub(crate) fn deliver_current() {
    let Some((process, mut pending)) = sched::with_current_thread_nosleep(|thread| {
        let pending = thread.module_signals.swap(0, AcqRel);
        (pending != 0).then(|| (Arc::clone(&thread.process), pending))
    })
    .flatten() else {
        return;
    };
    while pending != 0 {
        let signo = pending.trailing_zeros().saturating_add(1);
        pending &= !signal_bit(signo);
        crate::syscall::process_ctl::deliver_module_signal(&process, signo);
    }
}
