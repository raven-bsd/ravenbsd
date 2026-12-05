// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `exit(3)`.
use core::ffi::c_int;

use crate::unistd as io_core;

use raven_libc_sys::weak_hook;

fn nothing() {}

/// Exit-path diagnostic sink.
///
/// S752-4a used this to trace the startup fault; the investigation is complete, so the sink is
/// silent and the call sites stay as cheap markers.
pub(crate) fn trace(_prefix: &[u8], _value: usize) {}

weak_hook! {
    /// Run the registered `atexit` handlers (C41's registry; C61 owns its instance).
    pub(crate) fn __rl_funcs_on_exit() -> ();
    dummy = crate::stdlib::exit::nothing;
}

weak_hook! {
    /// Flush and close the stdio streams.
    pub(crate) fn __rl_stdio_exit() -> ();
    dummy = crate::stdlib::exit::nothing;
}

/// Terminate the process after the thread and exit handlers.
#[unsafe(no_mangle)]
pub extern "C" fn exit(status: c_int) -> ! {
    trace(b"exit-status=", status as usize);
    // The donor's order: the calling thread's C++ `thread_local` destructors first, then the
    // process `atexit` table (which includes the loader finaliser), then the stdio cleanup.
    crate::atexit_thread::thread_call_dtors();
    crate::exit_registry::set_exit_status(status);
    __rl_funcs_on_exit();
    __rl_stdio_exit();
    io_core::_exit::_exit(status)
}
