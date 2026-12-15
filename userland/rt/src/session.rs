// SPDX-License-Identifier: ISC AND BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Password terminal/signal sequencing adapted from FreeBSD lib/libc/gen/readpassphrase.c
// (OpenBSD revision 1.24).
// Copyright (c) 2000-2002, 2007, 2010 Todd C. Miller <Todd.Miller@courtesan.com>
//
// Permission to use, copy, modify, and distribute this software for any purpose with or
// without fee is hereby granted, provided that the above copyright notice and this
// permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD
// TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS.
// IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR
// CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR
// PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
// ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

//! Session-local prompts; inherited stdin/stderr, never a global console or fixed PTY.

use alloc_crate::string::String;
use alloc_crate::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use raven_abi::errno::Errno;
use raven_abi::signal::SigAction;
use raven_abi::types::Handle;
use raven_proto_tty::{
    TERMIOS_LEN, Termios, decode_termios_response, encode_get_termios_request,
    encode_set_termios_request,
};
use raven_scheme::Client;

const MAX_LINE: usize = 1024;
// FreeBSD readpassphrase clears ECHO and ECHONL, not the remaining local flags.
const ECHO: u32 = 0x8;
const ECHONL: u32 = 0x10;

trait PromptIo {
    fn read(&mut self, byte: &mut [u8]) -> Result<usize, Errno>;
    fn write(&mut self, bytes: &[u8]) -> Result<(), Errno>;
    fn termios(&mut self) -> Result<Termios, Errno>;
    fn set_termios(&mut self, termios: &Termios) -> Result<(), Errno>;
}

fn line_with(io: &mut impl PromptIo) -> Result<String, Errno> {
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let mut byte = [0];
        match io.read(&mut byte)? {
            0 => return Err(Errno::EIO),
            1 => {}
            _ => return Err(Errno::EIO),
        }
        if byte[0] == b'\n' || byte[0] == b'\r' {
            break;
        }
        if line.len() == MAX_LINE {
            oversized = true;
        } else {
            line.push(byte[0]);
        }
    }
    if oversized {
        return Err(Errno::E2BIG);
    }
    String::from_utf8(line).map_err(|_| Errno::EILSEQ)
}

fn password_with(io: &mut impl PromptIo, prompt: &str) -> Result<String, Errno> {
    let saved = io.termios()?;
    let mut hidden = saved;
    hidden.lflag &= !(ECHO | ECHONL);
    if let Err(error) = io.set_termios(&hidden) {
        // A protocol/readback failure can occur after the server applied the request.
        // Attempt restoration even when installing the hidden settings reports failure.
        io.set_termios(&saved)?;
        return Err(error);
    }
    let result = io.write(prompt.as_bytes()).and_then(|()| line_with(io));
    // Always restore the complete original record, including on EOF, write failure and EINTR.
    // A restore failure takes precedence: the caller must not proceed with authentication.
    let restored = loop {
        match io.set_termios(&saved) {
            Err(Errno::EINTR) => continue,
            result => break result,
        }
    };
    let newline = io.write(b"\n");
    restored?;
    let line = result?;
    newline?;
    Ok(line)
}

struct NativeIo {
    input: Handle,
    output: crate::stdio::InheritedFd,
}

impl NativeIo {
    fn inherited() -> Result<Self, Errno> {
        Ok(Self {
            input: crate::stdio::inherited_fd(0)?.ok_or(Errno::EBADF)?.handle,
            output: crate::stdio::inherited_fd(2)?.ok_or(Errno::EBADF)?,
        })
    }
}

impl PromptIo for NativeIo {
    fn read(&mut self, byte: &mut [u8]) -> Result<usize, Errno> {
        if CAUGHT.load(Ordering::SeqCst) != 0 {
            return Err(Errno::EINTR);
        }
        crate::stdio::read_stdin(byte)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        // Prompts and password-related newlines never participate in debug-console mirroring.
        crate::stdio::write_inherited(self.output, bytes)
    }
    fn termios(&mut self) -> Result<Termios, Errno> {
        let mut request = [0; TERMIOS_LEN];
        encode_get_termios_request(&mut request);
        let mut response = [0; TERMIOS_LEN];
        let count = Client::new().call(self.input, &request, &mut response)?;
        decode_termios_response(response.get(..count).ok_or(Errno::EPROTO)?)
            .map_err(|_| Errno::EPROTO)
    }
    fn set_termios(&mut self, termios: &Termios) -> Result<(), Errno> {
        let mut request = [0; TERMIOS_LEN];
        encode_set_termios_request(termios, &mut request);
        let mut response = [0; TERMIOS_LEN];
        let count = Client::new().call(self.input, &request, &mut response)?;
        let applied = decode_termios_response(response.get(..count).ok_or(Errno::EPROTO)?)
            .map_err(|_| Errno::EPROTO)?;
        if applied == *termios {
            Ok(())
        } else {
            Err(Errno::EPROTO)
        }
    }
}

/// Prompt on inherited stderr and read one line from inherited stdin.
pub fn read_line(prompt: &str) -> Result<String, Errno> {
    let mut io = NativeIo::inherited()?;
    io.write(prompt.as_bytes())?;
    line_with(&mut io)
}

/// Read a session password with echo disabled, restoring full attributes before returning.
///
/// Like BSD readpassphrase, catch terminating/job-control signals while echo is disabled,
/// restore terminal settings and dispositions, then replay them. No terminal-control support
/// means failure, never an echoing password or a console fallback.
pub fn read_password(prompt: &str) -> Result<String, Errno> {
    let mut io = NativeIo::inherited()?;
    loop {
        let signals = Signals::install()?;
        let result = password_with(&mut io, prompt);
        let caught = signals.restore()?;
        if restart_needed(caught) {
            continue;
        }
        if caught != 0 {
            return Err(Errno::EINTR);
        }
        return result;
    }
}

fn restart_needed(caught: u64) -> bool {
    // BSD SIGTSTP, SIGTTIN and SIGTTOU: restart after the replayed stop resumes.
    caught & ((1 << (18 - 1)) | (1 << (21 - 1)) | (1 << (22 - 1))) != 0
}

const SIGNALS: [u32; 9] = [14, 1, 2, 13, 3, 15, 18, 21, 22];
static ACTIVE: AtomicBool = AtomicBool::new(false);
static CAUGHT: AtomicU64 = AtomicU64::new(0);

extern "C" fn catch_signal(number: u32) {
    if number > 0 && number <= 64 {
        CAUGHT.fetch_or(1u64 << (number - 1), Ordering::SeqCst);
    }
}

struct Signals {
    saved: [SigAction; SIGNALS.len()],
    installed: usize,
}

fn action(number: u32, new: &SigAction, old: &mut SigAction) -> Result<(), Errno> {
    // SAFETY: both records are live ABI-sized buffers; SIGACTION copies them synchronously.
    Errno::from_ret(unsafe {
        crate::sys::syscall3(
            raven_abi::syscall::SIGACTION,
            number as usize,
            new as *const SigAction as usize,
            old as *mut SigAction as usize,
        )
    })
    .map(|_| ())
}

impl Signals {
    fn install() -> Result<Self, Errno> {
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(Errno::EBUSY);
        }
        CAUGHT.store(0, Ordering::SeqCst);
        let mut guard = Self {
            saved: [SigAction::default(); SIGNALS.len()],
            installed: 0,
        };
        let handler = SigAction {
            handler: catch_signal as *const () as usize,
            ..SigAction::default()
        };
        for (index, number) in SIGNALS.iter().enumerate() {
            action(*number, &handler, &mut guard.saved[index])?;
            guard.installed += 1;
        }
        Ok(guard)
    }

    fn restore(mut self) -> Result<u64, Errno> {
        self.restore_actions()?;
        let caught = CAUGHT.swap(0, Ordering::SeqCst);
        for number in SIGNALS {
            if caught & (1u64 << (number - 1)) != 0 {
                // SAFETY: scalar self-thread signal request; the kernel validates the signal.
                Errno::from_ret(unsafe {
                    crate::sys::syscall3(
                        raven_abi::syscall::THREAD_SIGQUEUE,
                        Handle::NONE.0 as usize,
                        number as usize,
                        0,
                    )
                })?;
            }
        }
        Ok(caught)
    }

    fn restore_actions(&mut self) -> Result<(), Errno> {
        while self.installed != 0 {
            let index = self.installed - 1;
            action(
                SIGNALS[index],
                &self.saved[index],
                &mut SigAction::default(),
            )?;
            self.installed = index;
        }
        Ok(())
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        let _ = self.restore_actions();
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
#[path = "session_ut.rs"]
mod tests;
