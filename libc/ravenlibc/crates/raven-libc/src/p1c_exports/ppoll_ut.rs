// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `ppoll` masked-wait tests.
//!
//! The host has no Raven kernel, so the kernel seam is a double: the temporary mask admits a
//! signal that was queued before the wait, the handler runs on the install return, and the wait
//! must report `EINTR` instead of sleeping. The previous mask is restored on every path.

use raven_libc_platform::Errno;

use super::*;

/// `SIGUSR1` (signal 10) is the admitted signal.
const SIGUSR1: i32 = 10;
/// The caller's old mask blocks `SIGUSR1`.
const OLD_MASK: u64 = 1 << (SIGUSR1 - 1);
/// The temporary mask admits `SIGUSR1`.
const TEMP_MASK: u64 = 0;

/// The kernel double for the masked wait.
struct FakeMaskedWait {
    blocked: u64,
    pending: u64,
    delivered: u32,
    handled: u32,
    installs: u32,
    restores: u32,
    slept: bool,
}

impl FakeMaskedWait {
    fn new() -> Self {
        Self {
            blocked: OLD_MASK,
            pending: OLD_MASK,
            delivered: 0,
            handled: 0,
            installs: 0,
            restores: 0,
            slept: false,
        }
    }
}

impl MaskedWait for FakeMaskedWait {
    fn install(&mut self, set: u64) -> Result<u64, Errno> {
        let previous = self.blocked;
        self.blocked = set;
        self.installs = self.installs.saturating_add(1);
        let admitted = self.pending & !self.blocked;
        if admitted != 0 {
            self.pending &= self.blocked;
            self.delivered = self.delivered.saturating_add(1);
        }
        Ok(previous)
    }

    fn wait(&mut self) -> Result<usize, Errno> {
        if self.delivered != self.handled {
            self.handled = self.delivered;
            return Err(Errno::EINTR);
        }
        self.slept = true;
        Ok(0)
    }

    fn restore(&mut self, old: u64) -> Result<(), Errno> {
        self.blocked = old;
        self.restores = self.restores.saturating_add(1);
        Ok(())
    }
}

#[test]
fn ppoll_with_pending_signal_and_no_ready_fd_returns_eintr() {
    let mut wait = FakeMaskedWait::new();
    let result = run_masked_wait(&mut wait, TEMP_MASK);
    assert_eq!(result, Err(Errno::EINTR));
    assert_eq!(
        wait.installs, 1,
        "the temporary mask must be installed before the wait"
    );
    assert_eq!(wait.restores, 1, "the previous mask must be restored");
    assert_eq!(
        wait.blocked, OLD_MASK,
        "the caller's old mask must be back after the call"
    );
    assert_eq!(
        wait.delivered, 1,
        "the admitted handler must run before ppoll returns"
    );
    assert!(
        !wait.slept,
        "ppoll must return EINTR, not sleep, after the admitted signal"
    );
}
