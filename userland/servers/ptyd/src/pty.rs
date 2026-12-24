// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The pty queues, foreground process group and session leader.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_tty_core::{Discipline, Event, Output, Settings, Termios, Winsize};

/// POSIX SIGHUP.
pub const SIGHUP: u32 = 1;
/// POSIX SIGINT.
pub const SIGINT: u32 = 2;
/// POSIX SIGQUIT.
pub const SIGQUIT: u32 = 3;
/// POSIX SIGWINCH.
pub const SIGWINCH: u32 = 28;

/// Where an interrupt/hangup signal is sent.
pub trait SignalSink {
    /// Signal a process id (positive) or process group id (negative).
    fn signal(&mut self, target: i32, signo: u32) -> Result<(), Errno>;
}

/// One pty pair.
pub struct Pty<S: SignalSink> {
    discipline: Discipline,
    winsize: Winsize,
    to_master: VecDeque<u8>,
    to_slave: VecDeque<u8>,
    eof: bool,
    fg_pgrp: i32,
    session_leader: i32,
    sink: S,
}

impl<S: SignalSink> Pty<S> {
    /// Create an empty canonical/echo pty pair.
    #[must_use]
    pub fn new(sink: S) -> Self {
        Self {
            discipline: Discipline::new(),
            winsize: Winsize::default(),
            to_master: VecDeque::new(),
            to_slave: VecDeque::new(),
            eof: false,
            fg_pgrp: 0,
            session_leader: 0,
            sink,
        }
    }

    /// Current mode/echo settings.
    #[must_use]
    pub fn settings(&self) -> Settings {
        self.discipline.settings()
    }

    /// Set the mode/echo settings and return the discarded pending input count.
    pub fn set_settings(&mut self, settings: Settings) -> usize {
        self.discipline.set_settings(settings)
    }

    /// The complete terminal attribute record shared by the master and the slave.
    #[must_use]
    pub fn termios(&self) -> Termios {
        self.discipline.termios()
    }

    /// Set the complete terminal attribute record and return the discarded pending input count.
    pub fn set_termios(&mut self, termios: Termios) -> usize {
        self.discipline.set_termios(termios)
    }

    /// The window size shared by the master and the slave.
    #[must_use]
    pub const fn winsize(&self) -> Winsize {
        self.winsize
    }

    /// Set the window size and signal the foreground group on an actual change.
    ///
    /// A fresh pair starts at `0x0` (NetBSD). An identical write is a no-op; a change is stored
    /// first and then sent as one `SIGWINCH` to the foreground process group (NetBSD
    /// `sys/kern/tty.c:1478-1487`, FreeBSD `tty_set_winsize` 1838-1845). A hung-up pair sends
    /// nothing, so a resize cannot reach a job after its terminal closed.
    pub fn set_winsize(&mut self, winsize: Winsize) {
        if self.winsize == winsize {
            return;
        }
        self.winsize = winsize;
        if self.eof || self.fg_pgrp <= 0 {
            return;
        }
        let _ = self.sink.signal(-self.fg_pgrp, SIGWINCH);
    }

    /// Drive input from the master side through the discipline.
    pub fn write_master(&mut self, data: &[u8]) {
        let mut output = Output::default();
        self.discipline.feed(data, &mut output);
        self.to_master.extend(output.echo);
        self.to_slave.extend(output.data);
        for line in output.lines {
            self.to_slave.extend(line);
        }
        for event in output.events {
            match event {
                Event::Interrupt => {
                    if self.fg_pgrp > 0 {
                        let _ = self.sink.signal(-self.fg_pgrp, SIGINT);
                    }
                }
                Event::EndOfFile => self.eof = true,
            }
        }
        if output.quit && self.fg_pgrp > 0 {
            let _ = self.sink.signal(-self.fg_pgrp, SIGQUIT);
        }
    }

    /// Write output from the slave side; it becomes readable on the master after `OPOST`.
    pub fn write_slave(&mut self, data: &[u8]) {
        let mut output = Vec::with_capacity(data.len());
        self.discipline.process_output(data, &mut output);
        self.to_master.extend(output);
    }

    /// Read bytes for the master side, `EAGAIN` while the slave is open, or `EIO` after it is
    /// gone. Queued master data drains first. Donor: FreeBSD `sys/kern/tty_pts.c:110 ptsdev_read`
    /// returns `EIO` at `:223` when the slave side is finished.
    pub fn read_master(&mut self, buffer: &mut [u8]) -> Result<usize, Errno> {
        if self.eof && self.to_master.is_empty() {
            return Err(Errno::EIO);
        }
        take(&mut self.to_master, buffer, self.eof)
    }

    /// Read bytes for the slave side, or `EAGAIN` when no data is queued.
    pub fn read_slave(&mut self, buffer: &mut [u8]) -> Result<usize, Errno> {
        take(&mut self.to_slave, buffer, self.eof)
    }

    /// Live readiness level for one endpoint (`GET_READY`).
    ///
    /// The endpoint is writable while the pair is alive. It is readable exactly when the
    /// endpoint's queue holds a byte or the pair is hung up; a poller that sees zero must not
    /// issue a read, because the read would block in the server. The level is computed from
    /// live state, never cached.
    #[must_use]
    pub fn readiness(&self, slave: bool) -> u32 {
        let queue = if slave {
            &self.to_slave
        } else {
            &self.to_master
        };
        let mut bits = raven_proto_tty::READY_WRITABLE;
        if !queue.is_empty() || self.eof {
            bits |= raven_proto_tty::READY_READABLE;
        }
        if self.eof {
            bits |= raven_proto_tty::READY_HUP;
        }
        bits
    }

    /// Discard pending input bytes, leaving queued output and EOF state intact.
    pub fn flush(&mut self) -> u32 {
        let pending = self.discipline.flush().saturating_add(self.to_slave.len());
        self.to_slave.clear();
        u32::try_from(pending).unwrap_or(u32::MAX)
    }

    /// Set the foreground process group.
    pub fn set_fg(&mut self, pgrp: i32) {
        self.fg_pgrp = pgrp;
    }

    /// The foreground process group.
    #[must_use]
    pub const fn fg(&self) -> i32 {
        self.fg_pgrp
    }

    /// Record the controlling session's leader pid (the process that acquired the ctty).
    ///
    /// FreeBSD `sys/kern/tty.c::tty_signal_sessleader` addresses the session leader, not the
    /// current foreground job; the kernel propagates the hangup to the foreground group when the
    /// leader exits.
    pub fn set_session_leader(&mut self, leader: i32) {
        self.session_leader = leader;
    }

    /// The recorded session leader pid, or zero before `TIOCSCTTY`.
    #[must_use]
    pub const fn session_leader(&self) -> i32 {
        self.session_leader
    }

    /// Hang up the pty; empty reads return zero from now on.
    ///
    /// FreeBSD `sys/kern/tty.c::tty_rel_gone` -> `ttydisc_modem(0)` sends `SIGHUP` to the
    /// session leader; the leader's exit then hangs up the foreground group. Without a recorded
    /// leader (legacy named pairs), keep addressing the foreground group so existing callers
    /// still get a hangup. Signal once, before the EOF state makes a repeated hangup a no-op.
    pub fn hangup(&mut self) {
        if !self.eof {
            if self.session_leader > 0 {
                let _ = self.sink.signal(self.session_leader, SIGHUP);
            } else if self.fg_pgrp > 0 {
                let _ = self.sink.signal(-self.fg_pgrp, SIGHUP);
            }
        }
        self.eof = true;
    }

    /// True after a hangup/^D.
    #[must_use]
    pub const fn is_eof(&self) -> bool {
        self.eof
    }
}

fn take(queue: &mut VecDeque<u8>, buffer: &mut [u8], eof: bool) -> Result<usize, Errno> {
    if queue.is_empty() {
        return if eof { Ok(0) } else { Err(Errno::EAGAIN) };
    }
    let count = buffer.len().min(queue.len());
    let mut written = 0usize;
    while written < count {
        if let Some(byte) = queue.pop_front() {
            buffer[written] = byte;
            written = written.saturating_add(1);
        }
    }
    Ok(written)
}

#[cfg(test)]
#[path = "pty_ut.rs"]
mod tests;
