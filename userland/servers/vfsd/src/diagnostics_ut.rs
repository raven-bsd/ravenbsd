// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;
use core::cell::Cell;

#[test]
fn release_idle_file_probes_do_not_format_or_print_operation_traces() {
    let calls = Cell::new(0);
    for _ in 0..2000 {
        operation_trace(false, || calls.set(calls.get() + 1));
    }
    assert_eq!(
        calls.get(),
        0,
        "ordinary readiness-file opens must not flood the console"
    );
}

#[test]
fn explicit_debug_trace_emits_each_requested_operation() {
    let calls = Cell::new(0);
    for _ in 0..3 {
        operation_trace(true, || calls.set(calls.get() + 1));
    }
    assert_eq!(calls.get(), 3);
}
