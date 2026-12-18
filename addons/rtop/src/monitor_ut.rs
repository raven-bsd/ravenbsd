// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Cpu, Process, Snapshot, View, render};
use ratatui::{Terminal, backend::TestBackend};
use std::time::Duration;

#[test]
fn parses_parentheses_and_uses_start_time_to_reject_pid_reuse() {
    let old =
        Process::parse("8193 (job ) (helper) R 1 1 1 0 -1 0 0 0 0 0 11 4 0 0 20 0 2 0 90 8192 2")
            .unwrap();
    let new =
        Process::parse("8193 (job ) (helper) S 1 1 1 0 -1 0 0 0 0 0 37 8 0 0 20 0 2 0 90 8192 2")
            .unwrap();
    let reused =
        Process::parse("8193 (new) S 1 1 1 0 -1 0 0 0 0 0 40 8 0 0 20 0 2 0 130 8192 2").unwrap();
    assert_eq!(old.command, "job ) (helper");
    assert_eq!(new.cpu_percent(&old, Duration::from_secs(1)), Some(30.0));
    assert_eq!(reused.cpu_percent(&old, Duration::from_secs(1)), None);
    assert_eq!(new.resident_pages, 2);
}

#[test]
fn cpu_usage_handles_idle_samples_and_counter_resets() {
    let before = Cpu::parse("cpu0 50 0 15 100 0 0 0 0").unwrap();
    let after = Cpu::parse("cpu0 60 0 25 180 0 0 0 0").unwrap();
    assert_eq!(after.percent(&before), Some(20.0));
    assert_eq!(before.percent(&after), None);
    assert_eq!(before.percent(&before), None);
}

#[test]
fn renders_a_compact_ascii_monitor_without_missing_numbers_as_zero() {
    let mut view = View::new(true);
    let mut snapshot = Snapshot::default();
    snapshot.memory = Some((128 * 1024 * 1024, 64 * 1024 * 1024));
    snapshot.processes.push(
        Process::parse("42 (worker) S 1 1 1 0 -1 0 0 0 0 0 11 4 0 0 20 0 2 0 90 8192 2").unwrap(),
    );
    view.apply(snapshot, Duration::from_secs(1));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    assert!(buffer.content().iter().all(|cell| cell.symbol().is_ascii()));
    let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(rendered.contains("worker"));
    assert!(rendered.contains("64.0"));
    assert!(rendered.contains("n/a"));
}
