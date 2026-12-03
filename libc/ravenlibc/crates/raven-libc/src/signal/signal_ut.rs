// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for `bsd_signal(3)`.

use super::*;

#[test]
fn bsd_signal_action_uses_sa_restart_and_masks_the_signal() {
    let action = bsd_signal_action(2, 0x1234);
    assert_eq!(action.sa_flags, SA_RESTART as i32);
    assert_eq!(action.sa_handler as usize, 0x1234);
    let mask = SigSet(action.sa_mask.bytes);
    assert!(matches!(mask.is_member(2), Ok(true)));
    assert!(matches!(mask.is_member(3), Ok(false)));
}

#[test]
fn bsd_signal_action_masks_each_requested_signal() {
    let action = bsd_signal_action(15, 0);
    let mask = SigSet(action.sa_mask.bytes);
    assert!(matches!(mask.is_member(15), Ok(true)));
    assert!(matches!(mask.is_member(14), Ok(false)));
}
