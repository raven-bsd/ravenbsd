// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `abort(3)`.
//!
//! FreeBSD `lib/libc/stdlib/abort.c::abort` (BSD-3-Clause) at
//! 133344405f532bd54ff3629a77d4c4e062f01fdb: set the mask to every signal except `SIGABRT`,
//! raise it, reset the disposition to `SIG_DFL` if a handler returned, raise it again, then
//! exit 1. The signal sequence is the transpiled `raven-libc-stdlib` exit path; this module
//! supplies the shell operations and keeps the existing diagnostic on descriptor 2.

use raven_libc_abi::generated::signal;
use raven_libc_signal::dispositions::Disposition;
use raven_libc_signal::kernel::SysKernel;
use raven_libc_signal::sigaction_abi::KernelSigAction;
use raven_libc_signal::{SigSet, maskops, send, sigaction};
use raven_libc_stdlib::exit::abort::{AbortOps, abort_sequence};

use crate::signal::DISP;

/// The shell operations of the donor `abort` sequence.
struct Ops;

impl AbortOps for Ops {
    fn unblock_sigabrt(&mut self) {
        // The donor sets the whole mask except `SIGABRT`, so an inherited block cannot defer the
        // raise. `sigprocmask` errors are ignored: the donor does the same and POSIX forbids
        // abort from returning.
        let mut mask = SigSet::empty();
        mask.fill();
        let _ = mask.del(signal::SIGABRT);
        let _ = maskops::pthread_sigmask(&SysKernel, signal::SIG_SETMASK, Some(&mask), None);
    }

    fn raise_sigabrt(&mut self) {
        let _ = send::raise(&SysKernel, &DISP, signal::SIGABRT);
    }

    fn reset_sigabrt_default(&mut self) {
        // The kernel table is the delivery authority, so reset it through the same raw 0x87
        // request the public `sigaction` shell uses; the libc mirror follows only after the
        // kernel accepted `SIG_DFL`.
        let action = KernelSigAction::default();
        // SAFETY: `SIGACTION` copies the 40-byte action from the live pointer and retains it not.
        let raw = unsafe {
            raven_libc_sys::arch::syscall3(
                raven_abi::syscall::SIGACTION,
                signal::SIGABRT as usize,
                &action as *const KernelSigAction as usize,
                0,
            )
        };
        if raw >= 0 {
            let _ = sigaction(&DISP, signal::SIGABRT, Some(&Disposition::DEFAULT), None);
        }
    }

    fn terminate(&mut self) {
        // The donor's `exit(1)`: abort already skipped the caller's atexit/stdio work.
        raven_libc_sys::sys::exit(1)
    }
}

/// Terminate abnormally by delivering `SIGABRT`.
#[unsafe(no_mangle)]
pub extern "C" fn abort() -> ! {
    const MESSAGE: &[u8] = b"libc: abort\n";
    // SAFETY: `DEBUG_WRITE` reads the constant for its length.
    unsafe {
        let _ = raven_libc_sys::arch::syscall3(0x03, 2, MESSAGE.as_ptr() as usize, MESSAGE.len());
    }
    let mut ops = Ops;
    abort_sequence(&mut ops);
    // `abort_sequence` ends in `terminate`, which never returns.
    raven_libc_sys::sys::exit(1)
}
