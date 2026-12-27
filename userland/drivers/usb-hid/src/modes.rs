// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Client helper for the `kbd:modes` state file used by keyboard drivers.

use raven_rt::fs::File;

use crate::{KBD_MODES_PATH, TerminalModes};

/// Open the console mode-state file, if the `kbd:` provider is available.
#[must_use]
pub fn open() -> Option<File> {
    raven_rt::fs::open(KBD_MODES_PATH, 0).ok()
}

/// Read the latest mode byte into `current`.
///
/// A failed or short read leaves the last known modes unchanged so a transient scheme error does
/// not flip an application-mode keyboard back to normal sequences.
pub fn refresh(file: &mut Option<File>, current: &mut TerminalModes) {
    let Some(file) = file.as_mut() else {
        return;
    };
    let mut byte = [0u8; 1];
    if matches!(file.read(&mut byte), Ok(1))
        && let Some(modes) = TerminalModes::from_wire(byte[0])
    {
        *current = modes;
    }
}
