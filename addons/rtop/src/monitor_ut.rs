// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Cpu, Process, Snapshot, View, render};
use ratatui::{Terminal, backend::TestBackend};
use std::time::Duration;

#[test]
fn trace_metrics_only_pair_matching_complete_syscalls_and_keep_loss_visible() {
    use raven_dtrace_core::capture::CaptureRecord;
    use raven_dtrace_user::capture_report::{Capture, Health};

    let rows = vec![
        CaptureRecord {
            kind: 1,
            pid: 7,
            tid: 4,
            id: 20,
            op: 0x62,
            ns: 100,
            ..CaptureRecord::EMPTY
        },
        CaptureRecord {
            kind: 2,
            pid: 99,
            tid: 4,
            id: 20,
            op: 0x62,
            ns: 120,
            ..CaptureRecord::EMPTY
        },
        CaptureRecord {
            kind: 2,
            pid: 7,
            tid: 4,
            id: 20,
            op: 0x62,
            ns: 150,
            status: 5,
            ..CaptureRecord::EMPTY
        },
        CaptureRecord {
            kind: 1,
            pid: 7,
            tid: 4,
            id: 21,
            op: 0x62,
            ns: 200,
            ..CaptureRecord::EMPTY
        },
    ];
    let capture = Capture {
        begin: None,
        end: None,
        records: rows,
        health: Health::Lossy,
        sequence_holes: Some(1),
        accounted_holes: Some(1),
        missing_in_transcript: Some(0),
        clipped: 0,
        malformed_lines: 0,
    };
    let result = super::trace::summary(capture);
    assert_eq!(result.health, Health::Lossy);
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0].pid, 7);
    assert_eq!(result.rows[0].completed, 1);
    assert_eq!(result.rows[0].errors, 1);
    assert_eq!(result.rows[0].max_ns, 50);
}

#[test]
fn ranks_network_by_the_process_that_transferred_payload() {
    let mut client =
        Process::parse("42 (client) S 1 1 1 0 -1 0 0 0 0 0 11 4 0 0 20 0 2 0 90 8192 2").unwrap();
    let mut netd =
        Process::parse("5 (netd) S 1 1 1 0 -1 0 0 0 0 0 11 4 0 0 20 0 2 0 90 8192 2").unwrap();
    client.io =
        super::model::Io::parse("rchar: 100\nwchar: 25\nnet_rx_bytes: 0\nnet_tx_bytes: 5\n");
    netd.io = super::model::Io::parse("rchar: 300\nwchar: 200\nnet_rx_bytes: 0\nnet_tx_bytes: 0\n");
    let snapshot = Snapshot {
        processes: vec![client.clone(), netd.clone()],
        ..Snapshot::default()
    };
    let mut view = View::new(true);
    view.apply(snapshot, Duration::ZERO);

    client.io =
        super::model::Io::parse("rchar: 400\nwchar: 125\nnet_rx_bytes: 128\nnet_tx_bytes: 70\n");
    netd.io = super::model::Io::parse("rchar: 700\nwchar: 700\nnet_rx_bytes: 0\nnet_tx_bytes: 0\n");
    let snapshot = Snapshot {
        processes: vec![client, netd],
        ..Snapshot::default()
    };
    view.apply(snapshot, Duration::from_secs(2));
    view.sort = super::ui::Sort::Network;
    let mut terminal = Terminal::new(TestBackend::new(108, 30)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(rendered.find("client").unwrap() < rendered.find("netd").unwrap());
    assert!(rendered.contains("64.0 B"));
    assert!(rendered.contains("32.5 B"));

    let mut restarted =
        Process::parse("42 (restarted) S 1 1 1 0 -1 0 0 0 0 0 11 4 0 0 20 0 2 0 91 8192 2")
            .unwrap();
    restarted.io =
        super::model::Io::parse("rchar: 500\nwchar: 500\nnet_rx_bytes: 500\nnet_tx_bytes: 500\n");
    view.apply(
        Snapshot {
            processes: vec![restarted],
            ..Snapshot::default()
        },
        Duration::from_secs(2),
    );
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(rendered.contains("--         --         restarted"));
}

#[test]
fn io_rates_distinguish_reset_or_missing_data_from_idle() {
    use super::model::{Io, rates};

    let elapsed = Duration::from_secs(1);
    assert_eq!(rates((0, 0), (0, 0), elapsed), Some((0.0, 0.0)));
    assert_eq!(rates((0, 5), (1, 0), elapsed), None);
    assert_eq!(rates((5, 5), (0, 0), Duration::ZERO), None);
    assert!(Io::parse("rchar: 1\nwchar: 2\n").unwrap().network.is_none());
}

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
    let snapshot = Snapshot {
        memory: Some((128 * 1024 * 1024, 64 * 1024 * 1024)),
        root_disk: Some((1024 * 1024 * 1024, 512 * 1024 * 1024)),
        processes: vec![
            Process::parse("42 (worker) S 1 1 1 0 -1 0 0 0 0 0 11 4 0 0 20 0 2 0 90 8192 2")
                .unwrap(),
        ],
        ..Snapshot::default()
    };
    view.apply(snapshot, Duration::from_secs(1));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    assert!(buffer.content().iter().all(|cell| cell.symbol().is_ascii()));
    let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(rendered.contains("worker"));
    assert!(rendered.contains("64.0"));
    assert!(rendered.contains("512.0 MiB / 1.0 GiB"));
    assert!(rendered.contains("n/a"));
}
