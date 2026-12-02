// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2000-2002, 2007, 2010 Todd C. Miller <Todd.Miller@courtesan.com>
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getpass`: the BSD compatibility wrapper over `readpassphrase`.
//!
//! The FreeBSD donor (`lib/libc/gen/readpassphrase.c:186-194`) is a static
//! `char buf[_PASSWORD_LEN + 1]` filled by `readpassphrase(prompt, buf,
//! sizeof(buf), RPP_ECHO_OFF)`; a NULL result clears the first byte and the
//! function always returns the static buffer.  The terminal prompt, the echo
//! off/on restore and the EOF/error handling are the existing `readpassphrase`
//! implementation (`crate::compat::readpassphrase`); this file owns the
//! static buffer lifetime and the C export.  The donor notice is reproduced
//! below; the derived file carries the repository BSD-3-Clause terms.
//!
//! Permission to use, copy, modify, and distribute this software for any
//! purpose with or without fee is hereby granted, provided that the above
//! copyright notice and this permission notice appear in all copies.
//!
//! THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
//! WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
//! MERCHANTABILITY AND FITNESS.  IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
//! ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
//! WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
//! ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
//! OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

use core::ffi::{c_char, c_int};

use raven_libc_compat::readpassphrase::{RPP_ECHO_OFF, readpassphrase};
use raven_libc_compat::seams::{Termios, TtyOps};

/// `_PASSWORD_LEN`: the donor's maximum password length, not counting the NUL.
const PASSWORD_LEN: usize = 128;

/// The donor's `static char buf[_PASSWORD_LEN + 1]`.
static mut BUFFER: [c_char; PASSWORD_LEN + 1] = [0; PASSWORD_LEN + 1];

/// The C-ABI terminal seam; the logic is `raven_libc_compat::readpassphrase`.
struct RealTty;

impl TtyOps for RealTty {
    fn open_tty(&mut self) -> Result<c_int, raven_libc_abi::errno::Errno> {
        let path = b"/dev/tty\0";
        // SAFETY: the path is NUL-terminated; O_RDWR|O_NOCTTY.
        let descriptor = unsafe {
            crate::compat::open(
                path.as_ptr().cast(),
                crate::compat::O_RDWR | crate::compat::O_NOCTTY,
            )
        };
        if descriptor < 0 {
            Err(raven_libc_abi::errno::Errno(crate::compat::ENOTTY as u16))
        } else {
            Ok(descriptor)
        }
    }

    fn tcgetattr(&mut self, fd: c_int) -> Result<Termios, raven_libc_abi::errno::Errno> {
        let mut termios = Termios::ZERO;
        // SAFETY: `termios` is writable and `fd` is open.
        if unsafe { crate::compat::tcgetattr(fd, &mut termios) } != 0 {
            return Err(raven_libc_abi::errno::Errno(crate::compat::ENOTTY as u16));
        }
        Ok(termios)
    }

    fn tcsetattr(
        &mut self,
        fd: c_int,
        termios: &Termios,
    ) -> Result<(), raven_libc_abi::errno::Errno> {
        // SAFETY: `termios` is readable and `fd` is open.
        if unsafe { crate::compat::tcsetattr(fd, crate::compat::TCSAFLUSH, termios) } != 0 {
            return Err(raven_libc_abi::errno::Errno(crate::compat::EINVAL as u16));
        }
        Ok(())
    }

    fn write(&mut self, fd: c_int, bytes: &[u8]) -> Result<usize, raven_libc_abi::errno::Errno> {
        // SAFETY: `bytes` is readable and `fd` is open.
        let count = unsafe { crate::compat::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if count < 0 {
            Err(raven_libc_abi::errno::Errno(crate::compat::EINVAL as u16))
        } else {
            Ok(usize::try_from(count).unwrap_or(0))
        }
    }

    fn read_byte(&mut self, fd: c_int) -> Result<Option<u8>, raven_libc_abi::errno::Errno> {
        let mut byte = 0u8;
        // SAFETY: `byte` is writable and `fd` is open.
        let count = unsafe { crate::compat::read(fd, (&mut byte as *mut u8).cast(), 1) };
        match count {
            0 => Ok(None),
            value if value > 0 => Ok(Some(byte)),
            _ => Err(raven_libc_abi::errno::Errno(crate::compat::EINVAL as u16)),
        }
    }

    fn close(&mut self, fd: c_int) {
        // SAFETY: `fd` is open.
        unsafe { crate::compat::close(fd) };
    }

    fn pending_signal(&mut self) -> Option<c_int> {
        None
    }
}

/// The wrapper body, generic over the terminal seam for the tests.
///
/// # Safety
/// `prompt` is NUL-terminated or null.
pub(crate) unsafe fn getpass_with<T: TtyOps>(tty: &mut T, prompt: *const c_char) -> *mut c_char {
    let buffer = core::ptr::addr_of_mut!(BUFFER).cast::<c_char>();
    // SAFETY: `prompt` is NUL-terminated or null; the buffer has PASSWORD_LEN+1 units.
    let prompt = unsafe { crate::compat::c_bytes(prompt, crate::compat::MAX_CSTR) };
    // SAFETY: the static buffer is writable for PASSWORD_LEN+1 units.
    let destination = unsafe { crate::compat::out_bytes(buffer, PASSWORD_LEN + 1) };
    let result = readpassphrase(tty, prompt, destination, RPP_ECHO_OFF);
    if result.is_none() {
        // SAFETY: the first byte of the static buffer is writable.
        unsafe { *buffer = 0 };
    }
    buffer
}

/// `getpass`: prompt on the controlling terminal with echo off.
///
/// # Safety
/// `prompt` is a NUL-terminated C string or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpass(prompt: *const c_char) -> *mut c_char {
    // SAFETY: forwarded C contract.
    unsafe { getpass_with(&mut RealTty, prompt) }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks
)]
#[path = "getpass_ut.rs"]
mod tests;
