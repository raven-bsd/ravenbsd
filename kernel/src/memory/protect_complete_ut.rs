// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `protect` completion contract.
//!
//! FreeBSD `sys/arm64/arm64/pmap.c` `pmap_protect` completes the broadcast `tlbi ...is` with
//! `dsb(ish); isb()`, and FreeBSD `sys/amd64/amd64/pmap.c` `pmap_invalidate_range` waits for
//! every target generation before it returns. A protection change whose invalidation is not
//! confirmed must not be reported as a success.

use super::*;

#[test]
fn protect_reports_a_failed_completion() {
    assert_eq!(protect_result(false), Err(Errno::EAGAIN));
}

#[test]
fn protect_reports_success_only_on_completion() {
    assert_eq!(protect_result(true), Ok(()));
}
