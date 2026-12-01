// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `__stack_chk_fail`, the C-ABI shell of the stack-smashing failure path.
//!
//! The failure sequence is the FreeBSD `__fail` transpilation in `raven-libc-ssp::fail`; this
//! module supplies the signal, log and exit hooks the transpiled sequence calls.
//! RavenBSD: glue for freebsd:lib/libc/secure/libc_stack_protector.c @
//! 133344405f532bd54ff3629a77d4c4e062f01fdb.

use core::ffi::c_int;

use raven_libc_abi::generated::signal;
use raven_libc_signal::dispositions::Disposition;
use raven_libc_signal::kernel::SysKernel;
use raven_libc_signal::{SigSet, maskops, send};
use raven_libc_ssp::fail::{self, FailHooks};

use crate::signal::DISP;

/// `LOG_CRIT`, the donor's `syslog(3)` priority.
const LOG_CRIT: c_int = 2;

struct Hooks;

impl FailHooks for Hooks {
    fn block_signals_except_abort(&self) {
        let mut mask = SigSet::empty();
        mask.fill();
        let _ = mask.del(signal::SIGABRT);
        let _ = maskops::pthread_sigmask(&SysKernel, signal::SIG_BLOCK, Some(&mask), None);
    }

    fn log(&self, msg: &[u8]) {
        let mut line = [0u8; 256];
        let Some(length) = crate::syslog::format_line(
            crate::syslog::ident(),
            crate::syslog::facility(),
            LOG_CRIT,
            msg,
            &mut line,
        ) else {
            return;
        };
        if crate::syslog::enabled(LOG_CRIT) {
            let _ = crate::ffi::platform::global().write(2, line.get(..length).unwrap_or(&[]));
        }
    }

    fn reset_abort_to_default(&self) {
        let _ = raven_libc_signal::sigaction(
            &DISP,
            signal::SIGABRT,
            Some(&Disposition::DEFAULT),
            None,
        );
    }

    fn raise_abort(&self) {
        let _ = send::raise(&SysKernel, &DISP, signal::SIGABRT);
    }

    fn exit_now(&self, status: c_int) -> ! {
        raven_libc_sys::sys::exit(status)
    }
}

/// `__stack_chk_fail`: log the donor message and abort through `SIGABRT`.
#[unsafe(no_mangle)]
pub extern "C" fn __stack_chk_fail() -> ! {
    fail::stack_chk_fail(&Hooks)
}
