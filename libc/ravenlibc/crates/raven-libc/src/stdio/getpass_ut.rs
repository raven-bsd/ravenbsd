// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getpass` donor tests with a scripted terminal seam.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::Errno;
use raven_libc_compat::seams::{Termios, TtyOps};

use super::*;

const ECHO: u32 = 0o10;

struct FakeTty {
    input: Vec<u8>,
    termios: Termios,
    writes: Vec<(c_int, Vec<u8>)>,
    lflag_log: Vec<u32>,
    open_error: Option<Errno>,
    closes: usize,
}

impl Default for FakeTty {
    fn default() -> Self {
        Self {
            input: Vec::new(),
            termios: Termios {
                c_lflag: ECHO,
                ..Termios::ZERO
            },
            writes: Vec::new(),
            lflag_log: Vec::new(),
            open_error: None,
            closes: 0,
        }
    }
}

impl TtyOps for FakeTty {
    fn open_tty(&mut self) -> Result<c_int, Errno> {
        if let Some(error) = self.open_error {
            return Err(error);
        }
        Ok(7)
    }

    fn tcgetattr(&mut self, _fd: c_int) -> Result<Termios, Errno> {
        Ok(self.termios)
    }

    fn tcsetattr(&mut self, _fd: c_int, termios: &Termios) -> Result<(), Errno> {
        self.lflag_log.push(termios.c_lflag);
        self.termios = *termios;
        Ok(())
    }

    fn write(&mut self, fd: c_int, bytes: &[u8]) -> Result<usize, Errno> {
        self.writes.push((fd, bytes.to_vec()));
        Ok(bytes.len())
    }

    fn read_byte(&mut self, _fd: c_int) -> Result<Option<u8>, Errno> {
        if self.input.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.input.remove(0)))
    }

    fn close(&mut self, _fd: c_int) {
        self.closes = self.closes.saturating_add(1);
    }

    fn pending_signal(&mut self) -> Option<c_int> {
        None
    }
}

fn c_bytes(pointer: *mut c_char) -> Vec<u8> {
    let mut out = Vec::new();
    let mut index = 0usize;
    loop {
        // SAFETY: the pointer is the static getpass buffer, terminated by readpassphrase.
        let byte = unsafe { *pointer.add(index) };
        if byte == 0 {
            return out;
        }
        out.push(byte as u8);
        index = index.saturating_add(1);
    }
}

#[test]
fn prompt_password_with_echo_off_and_restore() {
    let mut tty = FakeTty::default();
    tty.input = b"secret\n".to_vec();
    let prompt = b"Password: \0";
    // SAFETY: the prompt is NUL terminated.
    let result = unsafe { getpass_with(&mut tty, prompt.as_ptr().cast()) };
    assert!(!result.is_null());
    assert_eq!(c_bytes(result), b"secret");
    assert_eq!(tty.writes.first(), Some(&(7, b"Password: ".to_vec())));
    assert_eq!(tty.lflag_log.len(), 2);
    assert_eq!(tty.lflag_log[0] & ECHO, 0);
    assert_eq!(tty.lflag_log[1] & ECHO, ECHO);
}

#[test]
fn eof_returns_the_empty_static_buffer_and_restores_echo() {
    let mut tty = FakeTty::default();
    // SAFETY: a NULL prompt is accepted by the wrapper.
    let result = unsafe { getpass_with(&mut tty, core::ptr::null()) };
    assert!(!result.is_null());
    assert_eq!(c_bytes(result), b"");
    assert_eq!(tty.lflag_log.len(), 2);
    assert_eq!(tty.lflag_log[1] & ECHO, ECHO);
}

#[test]
fn one_character_password() {
    let mut tty = FakeTty::default();
    tty.input = b"x\n".to_vec();
    // SAFETY: a NULL prompt is accepted.
    let result = unsafe { getpass_with(&mut tty, core::ptr::null()) };
    assert_eq!(c_bytes(result), b"x");
}

#[test]
fn static_buffer_is_reused() {
    let mut tty = FakeTty::default();
    tty.input = b"first\n".to_vec();
    // SAFETY: a NULL prompt is accepted.
    let first = unsafe { getpass_with(&mut tty, core::ptr::null()) };
    tty.input = b"second\n".to_vec();
    // SAFETY: a NULL prompt is accepted.
    let second = unsafe { getpass_with(&mut tty, core::ptr::null()) };
    assert_eq!(first, second);
    assert_eq!(c_bytes(second), b"second");
}

#[test]
fn open_error_clears_the_buffer() {
    let mut tty = FakeTty::default();
    tty.open_error = Some(Errno(25));
    // SAFETY: a NULL prompt is accepted.
    let result = unsafe { getpass_with(&mut tty, core::ptr::null()) };
    assert!(!result.is_null());
    assert_eq!(c_bytes(result), b"");
}
