// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the recording fake-panel fixture.

use super::*;

#[test]
fn fake_panel_matches_the_uc8179_sequence() {
    let report = run_checks().expect("fake panel sequence");
    assert_eq!(report.init_commands, INIT_SEQUENCE.len());
    assert_eq!(report.init_bytes, INIT_BYTES);
    assert_eq!(report.init_fnv, INIT_FNV);
    assert_eq!(report.frame_bytes, FRAME_BYTES);
    assert_eq!(report.frame_fnv, FRAME_FNV);
    assert_eq!(report.busy_polls, MAX_BUSY_POLLS as u32);
    assert_eq!(report.busy_delays, MAX_BUSY_POLLS as u32);
}
