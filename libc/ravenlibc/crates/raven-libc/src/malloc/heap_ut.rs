// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Boundary tests for the TCB identity selector (S948).

use super::identity_from_tcb;

#[test]
fn cached_identity_requires_a_live_assigned_thread() {
    assert_eq!(identity_from_tcb(false, 0x1000_0000, 7), None);
    assert_eq!(identity_from_tcb(true, 0, 7), None);
    assert_eq!(identity_from_tcb(true, 0x1000_0000, 0), None);
    assert_eq!(identity_from_tcb(true, 0x1000_0000, -1), None);
    assert_eq!(identity_from_tcb(true, 0x1000_0000, 7), Some(7));
}
