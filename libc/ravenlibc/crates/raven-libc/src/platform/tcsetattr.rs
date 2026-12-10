// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `tcsetattr(3)`.

use core::ffi::c_int;

use raven_libc_abi::structs::Termios;

/// Apply `termios_p` to the terminal `fd` with the requested FreeBSD action.
///
/// `TCSANOW` installs the record immediately, `TCSADRAIN` first waits for pending output, and
/// `TCSAFLUSH` also discards pending input before the record is installed
/// (`lib/libc/gen/termios.c::tcsetattr`).
///
/// # Safety
/// `termios_p` is NULL or points to a readable `struct termios`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tcsetattr(
    fd: c_int,
    optional_actions: c_int,
    termios_p: *const Termios,
) -> c_int {
    if termios_p.is_null() {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EFAULT as u16,
        ));
        return -1;
    }
    // SAFETY: `termios_p` is the caller's readable struct termios.
    let value = unsafe { core::ptr::read(termios_p) };
    match raven_libc_platform::ioctl::tty::tcsetattr_action(
        crate::ffi::platform::global(),
        fd,
        optional_actions,
        &value,
    ) {
        Ok(()) => 0,
        Err(error) => {
            crate::ffi::errno::set(crate::platform::map_error(error));
            -1
        }
    }
}
