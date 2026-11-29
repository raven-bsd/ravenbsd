// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// Portions Copyright (c) 2002 Hiroaki Etoh, Federico G. Schwindt, and Miodrag Vallat.
// All rights reserved.
//
// The `__fail` sequence below is redistributed under the donor's BSD-2-Clause terms:
// 1. Redistributions of source code must retain the above copyright notice, this list of
//    conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright notice, this list
//    of conditions and the following disclaimer in the documentation and/or other
//    materials provided with the distribution.
// THIS SOFTWARE IS PROVIDED BY THE AUTHORS ``AS IS'' AND ANY EXPRESS OR IMPLIED
// WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND
// FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHORS OR
// CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
// CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
// OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND
// ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
// NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF
// ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//!
//! The `__stack_chk_guard` data symbol and the `__stack_chk_fail` entry point of the C ABI.
//!
//! C50's `raven-libc-ssp` owns the canary logic (`compute_guard`, the failure sequence and the
//! `*_chk` cores); the shell owns the storage the compiler reads and the platform hooks of the
//! failure path. `__raven_libc_start` step 8 writes the word once from `AT_RANDOM` and never
//! calls an entropy syscall (`R-17`).
//!
//! The host test build keeps the same storage for the unit test but does not export the C name;
//! the target archive symbol is checked by `tests/archive_exports.rs`.
//!
//! RavenBSD: the `__stack_chk_fail` sequence is the `__fail` body of
//! freebsd:lib/libc/secure/libc_stack_protector.c @
//! 133344405f532bd54ff3629a77d4c4e062f01fdb.

/// The donor `__fail` message of `__stack_chk_fail`.
pub(crate) const STACK_OVERFLOW_MESSAGE: &[u8] = b"stack overflow detected; terminated";

#[cfg(target_os = "none")]
mod stack_overflow {
    use core::ffi::c_int;

    use raven_libc_abi::generated::signal;
    use raven_libc_signal::dispositions::Disposition;
    use raven_libc_signal::kernel::SysKernel;
    use raven_libc_signal::{SigSet, maskops, send};

    use crate::signal::DISP;

    use super::STACK_OVERFLOW_MESSAGE;

    /// `LOG_CRIT`, the donor's `syslog(3)` priority.
    const LOG_CRIT: c_int = 2;

    /// The donor `__fail` sequence: block every signal but `SIGABRT`, log, reset
    /// `SIGABRT` to `SIG_DFL`, raise it, then `_exit(127)` if it did not kill us.
    fn fail(message: &[u8]) -> ! {
        let mut mask = SigSet::empty();
        mask.fill();
        let _ = mask.del(signal::SIGABRT);
        let _ = maskops::pthread_sigmask(&SysKernel, signal::SIG_BLOCK, Some(&mask), None);

        // A log that is closed or full must not keep the failure from aborting.
        let mut line = [0u8; 256];
        if let Some(length) = crate::syslog::format_line(
            crate::syslog::ident(),
            crate::syslog::facility(),
            LOG_CRIT,
            message,
            &mut line,
        ) {
            if crate::syslog::enabled(LOG_CRIT) {
                let _ = crate::ffi::platform::global().write(2, line.get(..length).unwrap_or(&[]));
            }
        }

        let _ = raven_libc_signal::sigaction(
            &DISP,
            signal::SIGABRT,
            Some(&Disposition::DEFAULT),
            None,
        );
        let _ = send::raise(&SysKernel, &DISP, signal::SIGABRT);
        raven_libc_sys::sys::exit(127)
    }

    /// `__stack_chk_fail`: the C runtime calls this when the canary changed.
    #[unsafe(no_mangle)]
    pub extern "C" fn __stack_chk_fail() -> ! {
        fail(STACK_OVERFLOW_MESSAGE)
    }
}

/// The process stack-protector canary word (`__stack_chk_guard`).
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub static mut __stack_chk_guard: usize = 0;

/// The host-test copy of the guard; it is not a C symbol on the host.
#[cfg(not(target_os = "none"))]
#[allow(non_upper_case_globals)] // the C name of the symbol
static mut __stack_chk_guard: usize = 0;

/// Store the canary computed by the start path.
#[inline(never)] // keep the store in this member so the start object has no data reference
pub(crate) fn set(value: usize) {
    // SAFETY: `__raven_libc_start` calls this once, before any other thread exists, and every
    // other access is a compiler-inserted read of the same word.
    unsafe {
        core::ptr::addr_of_mut!(__stack_chk_guard).write(value);
    }
}

/// The stored canary (host unit test only).
#[cfg(test)]
pub(crate) fn get() -> usize {
    // SAFETY: the test reads the word it just wrote on the same thread.
    unsafe { core::ptr::addr_of!(__stack_chk_guard).read() }
}

#[cfg(test)]
#[path = "__stack_chk_guard_ut.rs"]
mod tests;
