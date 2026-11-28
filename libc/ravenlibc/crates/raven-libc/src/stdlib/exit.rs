// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `exit(3)`.
use core::ffi::c_int;

use crate::unistd as io_core;

use raven_libc_sys::weak_hook;

fn nothing() {}

/// S752-4a: report one exit-path marker to the kernel diagnostic sink.
#[cfg(target_os = "none")]
pub(crate) fn trace(prefix: &[u8], value: usize) {
    let mut buffer = [b' '; 64];
    let mut position = 0usize;
    for byte in prefix {
        buffer[position] = *byte;
        position += 1;
    }
    let digits = b"0123456789abcdef";
    let mut started = false;
    for index in (0..16).rev() {
        let digit = (value >> (index * 4)) & 0xf;
        if digit != 0 || started || index == 0 {
            buffer[position] = digits[digit as usize];
            position += 1;
            started = true;
        }
    }
    buffer[position] = b'\n';
    position += 1;
    let _ = raven_libc_sys::sys::debug_write(&buffer[..position]);
}

/// S752-4a: no-op form for host tests.
#[cfg(not(target_os = "none"))]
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

/// Terminate the process after the exit handlers.
#[unsafe(no_mangle)]
pub extern "C" fn exit(status: c_int) -> ! {
    trace(b"exit-status=", status as usize);
    __rl_funcs_on_exit();
    __rl_stdio_exit();
    io_core::_exit::_exit(status)
}
