// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The `__libc_single_threaded` data symbol of the C ABI.
//!
//! GNU libc keeps a `char` that is one while the process has a single thread and
//! zero once another thread may exist; gnulib consumers such as `clean-temp.c`
//! read it to skip their thread locks. DragonFly BSD documents the same
//! contract in `sys/sys/single_threaded.h`: a zero value means the process might
//! be multi-threaded. RavenBSD provides threads, so the shell initialises the
//! flag to zero, the always-safe answer, as `include/sys/single_threaded.h`
//! states. The storage is writable because the C declaration is `extern char`,
//! even though no Raven code currently clears it.
//!
//! The host test build keeps the same storage for the unit test but does not
//! export the C name; the target archive symbol is checked by the ABI map gate.

/// The single-threaded hint (`__libc_single_threaded`); zero means "may be multi-threaded".
#[cfg(target_os = "none")]
#[allow(non_upper_case_globals)] // the C name of the symbol
#[unsafe(no_mangle)]
pub static mut __libc_single_threaded: u8 = 0;

/// The host-test copy of the flag; it is not a C symbol on the host.
#[cfg(not(target_os = "none"))]
#[allow(non_upper_case_globals)] // the C name of the symbol
static mut __libc_single_threaded: u8 = 0;

/// The flag value (host unit test only).
#[cfg(test)]
pub(crate) fn get() -> u8 {
    // SAFETY: the test reads the flag on the same thread and no code mutates it.
    unsafe { core::ptr::addr_of!(__libc_single_threaded).read() }
}

#[cfg(test)]
#[path = "__libc_single_threaded_ut.rs"]
mod tests;
