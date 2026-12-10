// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the exec commit's signal inheritance and close-on-exec rules.

use super::*;
use crate::process::status::{SIGUSR1, SIGUSR2};

fn pending(signo: u32) -> PendingSignal {
    PendingSignal {
        signo,
        sender: 1,
        code: 0,
        uid: 0,
        value: 0,
    }
}

#[test]
fn pending_signals_keep_held_and_drop_caught_at_exec() {
    let mut sigacts = SigActs::new();
    sigacts.set(
        SIGUSR1,
        SigAction {
            handler: 0x40_0000,
            mask: 0,
            flags: 0,
        },
    );
    let mut signals = alloc::collections::VecDeque::new();
    signals.push_back(pending(SIGUSR1));
    signals.push_back(pending(SIGUSR2));
    retain_pending_signals(&sigacts, &mut signals);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals.front().map(|signal| signal.signo), Some(SIGUSR2));
}

#[test]
fn pending_signals_for_an_ignored_disposition_survive_exec() {
    let mut sigacts = SigActs::new();
    sigacts.set(
        SIGUSR1,
        SigAction {
            handler: SIG_IGN,
            mask: 0,
            flags: 0,
        },
    );
    let mut signals = alloc::collections::VecDeque::new();
    signals.push_back(pending(SIGUSR1));
    retain_pending_signals(&sigacts, &mut signals);
    assert_eq!(signals.len(), 1);
}
