// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Cpu, Process, Snapshot, View, edit_filter, render};
use crate::theme::DashboardTheme;
use crate::ui::{DetailFocus, KillSignal, QuitChoice, SignalStatus};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use std::time::Duration;

#[test]
fn dashboard_delay_is_positive_and_live_capture_keeps_sampling() {
    assert!(super::sample_delay(None).is_err());
    for bad in ["0", "-1", "1.5", "invalid"] {
        assert!(super::sample_delay(Some(bad.into())).is_err());
    }
    let delay = super::sample_delay(Some("3".into())).unwrap();
    assert_eq!(super::sample_interval(delay, false), Duration::from_secs(3));
    assert_eq!(super::sample_interval(delay, true), Duration::from_secs(1));
    assert_eq!(
        super::sample_delay(Some("1".into())).unwrap(),
        Duration::from_secs(1)
    );
}

#[test]
fn terminal_hangup_recognizes_eof_and_broken_pipe() {
    for kind in [
        std::io::ErrorKind::UnexpectedEof,
        std::io::ErrorKind::BrokenPipe,
    ] {
        assert!(super::terminal_hangup(&std::io::Error::new(
            kind,
            "PTY closed"
        )));
    }
    assert!(!super::terminal_hangup(&std::io::Error::new(
        std::io::ErrorKind::WouldBlock,
        "still open"
    )));
}

#[test]
fn ignored_keys_do_not_dirty_the_dashboard() {
    let mut view = View::new(false, DashboardTheme::default());
    assert_eq!(
        super::apply_key(&mut view, KeyCode::F(12).into()),
        Some(false)
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Down.into()),
        Some(false)
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Char('/').into()),
        Some(true)
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Backspace.into()),
        Some(false)
    );
}

#[test]
fn snapshot_prefers_one_open_and_keeps_unavailable_data_absent() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("rtop-snapshot-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("snapshot-v1");
    let data = concat!(
        "cpu 4 0 0 6 0\n\0MemTotal: 1024 kB\nMemFree: 512 kB\n\0",
        "1.25 0.64 0.05 2/7 8193\n\x00127.50 190.40\n\0\0",
        "42 (worker) S 1 1 1 0 -1 0 17 0 3 0 24 6 0 0 20 0 2 0 124 36864 3\t\n",
    );
    fs::write(&path, data).unwrap();
    let s = super::model::snapshot(&root).unwrap();
    assert_eq!(s.cpus.len(), 1);
    assert_eq!(s.processes[0].pid, 42);
    assert!(s.processes[0].io.is_none());
    assert!(s.net.is_empty());
    assert_eq!(s.memory, Some((1_048_576, 524_288)));
    assert_eq!(s.uptime, Some(127));
    assert_eq!(s.load, Some([1.25, 0.64, 0.05]));
    fs::write(path, "truncated").unwrap();
    assert!(super::model::snapshot(&root).is_err());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn snapshot_uses_batched_process_records() {
    use std::fs;

    let root = std::env::temp_dir().join(format!("rtop-proc-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("processes"),
        concat!(
            "42 (worker ) with spaces) S 1 1 1 0 -1 0 17 0 3 0 24 6 0 0 20 0 2 0 124 36864 3\t4096 32 19 11\n",
            "43 (no io) R 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 125 4096 1\t\n",
        ),
    )
    .unwrap();
    let snapshot = super::model::snapshot(&root).unwrap();
    fs::remove_dir_all(&root).unwrap();

    assert_eq!(snapshot.processes.len(), 2);
    let worker = &snapshot.processes[0];
    assert_eq!(worker.key(), (42, 124));
    assert_eq!(worker.command, "worker ) with spaces");
    assert_eq!(worker.cpu, 30);
    assert_eq!(worker.resident_pages, 3);
    let io = worker.io.as_ref().unwrap();
    assert_eq!(io.logical, (4096, 32));
    assert_eq!(io.network, Some((19, 11)));
    assert!(snapshot.processes[1].io.is_none());
}

#[test]
fn filter_backspace_accepts_both_terminal_encodings() {
    let mut view = View::new(false, DashboardTheme::default());
    view.filtering = true;
    let ctrl = KeyModifiers::CONTROL;
    for (key, expected) in [
        (KeyCode::Char('é').into(), "é"),
        (KeyCode::Char('h').into(), "éh"),
        (KeyEvent::new(KeyCode::Char('h'), ctrl), "é"),
        (KeyEvent::new(KeyCode::Char('x'), ctrl), "é"),
        (KeyCode::Backspace.into(), ""),
    ] {
        edit_filter(&mut view, key);
        assert_eq!(view.filter, expected, "{key:?}");
    }
}

#[test]
fn dashboard_uses_terminal_edges_with_no_shadow_rows() {
    let theme = DashboardTheme::default();
    let view = View::new(false, theme);
    for (width, height) in [(108, 30), (180, 40)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(frame, &view)).unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(0, 0)].symbol(), "╭");
        assert_eq!(buf[(width - 1, 0)].symbol(), "╮");
        assert_eq!(buf[(0, height - 1)].symbol(), "╰");
        assert_eq!(buf[(width - 1, height - 1)].symbol(), "╯");
        let footer: String = (0..width)
            .map(|column| buf[(column, height - 2)].symbol())
            .collect();
        assert!(footer.contains("q quit"));
        assert_eq!(buf[(0, height - 1)].bg, theme.surface);
    }
}

#[test]
fn default_dashboard_uses_sysinspect_pink_rules_and_panel_order() {
    let view = View::new(false, DashboardTheme::default());
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    for label in ["System top", "CPU", "Mem", "Disks", "Net", "Proc"] {
        assert!(text.contains(label), "missing {label}");
    }
    let rule_colors: std::collections::BTreeSet<_> = buffer
        .content()
        .iter()
        .filter(|cell| cell.symbol() == "/")
        .map(|cell| format!("{:?}", cell.fg))
        .collect();
    assert!(rule_colors.len() > 2, "expected a multi-colour rule");
}

#[test]
fn theme_precedence_prefers_session_roles_then_user_and_system_files() {
    use ratatui::style::Color;
    use raven_theme::{Palette, Rgb, Role};
    use std::{fs, path::Path};

    let system = Path::new("../../etc/raven/theme.toml");
    let dir = std::env::temp_dir().join(format!("rtop-theme-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let user = dir.join("theme.toml");
    let missing = dir.join("absent.toml");
    let no_theme = DashboardTheme::resolve(None, DashboardTheme::configured(&missing, &missing));
    assert_eq!(no_theme.primary, Color::Indexed(200));
    let system_theme = DashboardTheme::configured(&missing, system).unwrap();
    assert_eq!(system_theme.name, "ravenbsd");
    fs::write(&user, "[theme]\nname = 'mono'\nbackground = '#101112'\n").unwrap();
    let configured = DashboardTheme::configured(&user, system).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(configured.name, "mono");
    let mut env = Palette::raven_violet();
    env.set(Role::Accent, Rgb::new(0x10, 0xab, 0xf0));
    let theme = DashboardTheme::resolve(Some(env), Some(configured));
    assert_eq!(theme.primary, Color::Rgb(0x10, 0xab, 0xf0));
    assert_eq!(theme.surface, Color::Rgb(0x10, 0x11, 0x12));
}

#[test]
fn ravenbsd_palette_resolves_to_exact_dashboard_tokens() {
    use ratatui::style::Color;
    use raven_theme::{Palette, Rgb};

    let theme = DashboardTheme::resolve(None, Some(Palette::ravenbsd()));
    let rgb = |c: Rgb| Color::Rgb(c.r, c.g, c.b);
    assert_eq!(theme.surface, rgb(Rgb::new(0x26, 0x26, 0x26)));
    assert_eq!(theme.overlay, rgb(Rgb::new(0x1c, 0x1c, 0x1c)));
    assert_eq!(theme.modal_fg, rgb(Rgb::new(0xee, 0xee, 0xee)));
    assert_eq!(theme.button_fg, rgb(Rgb::new(0xff, 0xff, 0xff)));
    assert_eq!(theme.highlight, rgb(Rgb::new(0xaf, 0x5f, 0xaf)));
    assert_eq!(theme.primary, rgb(Rgb::new(0xff, 0x00, 0xd7)));
    assert_eq!(theme.processing[1], rgb(Rgb::new(0x5f, 0x00, 0xaf)));
    assert_eq!(theme.success[2], rgb(Rgb::new(0x00, 0xff, 0xaf)));
    assert_eq!(theme.warning[2], rgb(Rgb::new(0xd7, 0xaf, 0x00)));
    assert_eq!(theme.error[2], rgb(Rgb::new(0xff, 0x00, 0x87)));
    assert_eq!(theme.flame[0], rgb(Rgb::new(0xff, 0x00, 0x87)));
    assert_eq!(theme.button_selected_bg, rgb(Rgb::new(0xff, 0x5f, 0xaf)));
    assert_eq!(theme.button_unselected_bg, rgb(Rgb::new(0x94, 0x94, 0x94)));
    assert_eq!(theme.quit_frame[2], rgb(Rgb::new(0x00, 0xff, 0xff)));
    assert_eq!(theme.quit_message[4], rgb(Rgb::new(0xff, 0x5f, 0x87)));
}

#[test]
fn crossterm_dashboard_replays_through_the_hdmi_framebuffer_and_restores_shell() {
    use crossterm::{execute, terminal};
    use ratatui::{TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect};
    use raven_fb::{PixelFormat, ScreenBuffer, TextConsole};

    let (columns, rows) = (108, 30);
    let area = Rect::new(0, 0, columns, rows);
    let mut backend = CrosstermBackend::new(Vec::new());
    execute!(
        backend,
        terminal::EnterAlternateScreen,
        crossterm::cursor::Hide
    )
    .unwrap();
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Fixed(area),
        },
    )
    .unwrap();
    let mut view = View::new(false, DashboardTheme::default());
    view.apply(
        Snapshot {
            cpus: vec![
                Cpu::parse("cpu 10 0 0 10 0 0 0 0").unwrap(),
                Cpu::parse("cpu0 10 0 0 10 0 0 0 0").unwrap(),
            ],
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    view.apply(
        Snapshot {
            cpus: vec![
                Cpu::parse("cpu 100 0 0 20 0 0 0 0").unwrap(),
                Cpu::parse("cpu0 100 0 0 20 0 0 0 0").unwrap(),
            ],
            ..Snapshot::default()
        },
        Duration::from_secs(1),
    );
    execute!(terminal.backend_mut(), terminal::BeginSynchronizedUpdate).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    execute!(terminal.backend_mut(), terminal::EndSynchronizedUpdate).unwrap();
    let commands = terminal.backend().writer();

    let (width, height) = (u32::from(columns) * 8, u32::from(rows) * 16);
    let mut pixels = vec![0; (width * height * 4) as usize];
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height,
        pitch: width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).unwrap();
    console.clear(&mut screen).unwrap();
    console
        .write(&mut screen, b"\x1b[?25lRavenBSD shell")
        .unwrap();
    let shell = screen.pixels.to_vec();
    for data in commands.chunks(7) {
        console.write(&mut screen, data).unwrap();
    }
    assert!(console.presentation_ready());
    assert_ne!(screen.pixels, shell);
    let has_color = |index| {
        let rgba = screen
            .format
            .encode(raven_fb::Color::ansi256(index))
            .to_le_bytes();
        screen.pixels.chunks_exact(4).any(|pixel| pixel == rgba)
    };
    assert!(has_color(235), "SysInspect panel background");
    assert!(has_color(92), "SysInspect pink title gradient");
    assert!(has_color(216) || has_color(222), "CPU flame");
    console.write(&mut screen, b"\x1b[?1049l").unwrap();
    assert_eq!(screen.pixels, shell);
}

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
fn recorded_trace_replays_its_footer_and_syscalls() {
    use raven_dtrace_core::{
        capture::CaptureRecord,
        capture_serial::{Begin, End, Frame, Mode, Reason, encode},
    };
    use raven_dtrace_user::capture_report::Health;
    use std::fs;

    let entry = CaptureRecord {
        seq: 1,
        ns: 10,
        root: 1,
        id: 1,
        pid: 7,
        tid: 4,
        kind: 1,
        op: 5,
        ..CaptureRecord::EMPTY
    };
    let mut transcript = Vec::new();
    for frame in [
        Frame::Begin(Begin {
            generation: 1,
            mode: Mode::Pid,
            target: 7,
            flags: 0,
            start_ns: 10,
            deadline_ns: 100,
        }),
        Frame::Event(1, entry),
        Frame::Event(
            1,
            CaptureRecord {
                seq: 2,
                kind: 2,
                ns: 80,
                ..entry
            },
        ),
        Frame::End(End {
            generation: 1,
            cut_ns: 100,
            attempts: 2,
            emitted: 2,
            full: 0,
            unsupported: 0,
            copy: 0,
            coverage: 0,
            discard: 0,
            reason: Reason::Deadline,
        }),
    ] {
        transcript.extend_from_slice(encode(frame).unwrap().as_bytes());
    }
    let path = std::env::temp_dir().join(format!("rtop-trace-test-{}.log", std::process::id()));
    fs::write(&path, transcript).unwrap();
    let report = super::trace::load(&path).unwrap();
    fs::remove_file(path).unwrap();
    assert_eq!(report.health, Health::Clean);
    assert_eq!(report.rows[0].completed, 1);
    assert_eq!(report.rows[0].max_ns, 70);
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
    let mut view = View::new(true, DashboardTheme::default());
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
    let row = rendered
        .as_bytes()
        .chunks(108)
        .map(|row| std::str::from_utf8(row).unwrap())
        .find(|row| row.contains("restarted"))
        .unwrap();
    assert_eq!(row.matches("--").count(), 2);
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
fn cpu_flame_renders_braille_subpixels() {
    let mut view = View::new(false, DashboardTheme::default());
    view.apply(
        Snapshot {
            cpus: vec![
                Cpu::parse("cpu 10 0 0 10 0 0 0 0").unwrap(),
                Cpu::parse("cpu0 10 0 0 10 0 0 0 0").unwrap(),
            ],
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    view.apply(
        Snapshot {
            cpus: vec![
                Cpu::parse("cpu 100 0 0 20 0 0 0 0").unwrap(),
                Cpu::parse("cpu0 100 0 0 25 0 0 0 0").unwrap(),
                Cpu::parse("cpu1 90 0 0 40 0 0 0 0").unwrap(),
            ],
            ..Snapshot::default()
        },
        Duration::from_secs(1),
    );
    let mut terminal = Terminal::new(TestBackend::new(108, 30)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    let braille = buffer
        .content()
        .iter()
        .filter(|cell| {
            cell.symbol()
                .chars()
                .any(|ch| ('\u{2800}'..='\u{28ff}').contains(&ch))
        })
        .count();
    assert!(braille > 0, "expected Braille flame glyphs");
}

#[test]
fn network_flame_renders_braille_and_overlays_interfaces() {
    use std::collections::BTreeMap;
    let mut view = View::new(false, DashboardTheme::default());
    let mut net = BTreeMap::new();
    net.insert("eth0".to_owned(), (1024u64, 2048u64));
    view.apply(
        Snapshot {
            net,
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    let mut net = BTreeMap::new();
    net.insert("eth0".to_owned(), (8192u64, 16384u64));
    view.apply(
        Snapshot {
            net,
            ..Snapshot::default()
        },
        Duration::from_secs(1),
    );
    let mut terminal = Terminal::new(TestBackend::new(108, 30)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    let symbols: Vec<_> = buffer.content().iter().map(|cell| cell.symbol()).collect();
    let has_flame = symbols.iter().any(|symbol| {
        symbol
            .chars()
            .any(|ch| ('\u{2800}'..='\u{28ff}').contains(&ch) && ch != '\u{28ff}')
    });
    assert!(has_flame, "expected Braille network flame glyphs");
    let rendered: String = symbols.iter().copied().collect();
    assert!(rendered.contains("eth0"));
}

#[test]
fn quit_confirmation_defaults_to_no_and_accepts_keys() {
    let mut view = View::new(false, DashboardTheme::default());
    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    assert!(view.show_quit);
    assert_eq!(view.quit_choice, QuitChoice::No);

    assert_eq!(
        super::apply_key(&mut view, KeyCode::Enter.into()),
        Some(true)
    );
    assert!(!view.show_quit);

    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    assert!(!view.show_quit);

    assert_eq!(
        super::apply_key(&mut view, KeyCode::Char('q').into()),
        Some(true)
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Right.into()),
        Some(true)
    );
    assert_eq!(view.quit_choice, QuitChoice::Yes);
    assert_eq!(super::apply_key(&mut view, KeyCode::Enter.into()), None);
    assert!(!view.show_quit);

    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Char('n').into()),
        Some(true)
    );
    assert!(!view.show_quit);

    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    assert_eq!(super::apply_key(&mut view, KeyCode::Char('y').into()), None);
    assert!(!view.show_quit);

    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(super::apply_key(&mut view, ctrl_c), None);
}

#[test]
fn quit_confirmation_renders_marmalade_prompt_and_rainbow_frame() {
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier};

    let mut view = View::new(false, DashboardTheme::default());
    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    let mut terminal = Terminal::new(TestBackend::new(108, 30)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(rendered.contains("Are you sure you want to quit?"));
    assert!(rendered.contains("Yes"));
    assert!(rendered.contains("No"));
    assert!(!rendered.contains('猫') && !rendered.contains('咪'));

    let modal = Rect::new(28, 12, 52, 6);
    assert_eq!(buffer[(modal.x, modal.y)].symbol(), "╭");
    assert_eq!(buffer[(modal.x, modal.y)].bg, Color::Indexed(234));
    let frame_colors: std::collections::BTreeSet<String> = (modal.x..modal.right())
        .flat_map(|x| [modal.y, modal.bottom() - 1].map(|y| format!("{:?}", buffer[(x, y)].fg)))
        .collect();
    assert!(
        frame_colors.len() > 2,
        "expected a multi-colour rainbow frame, got {frame_colors:?}"
    );
    assert_eq!(buffer[(modal.x + 1, modal.y + 1)].bg, Color::Indexed(234));
    assert!(
        buffer
            .content()
            .iter()
            .any(|cell| { cell.symbol() == "N" && cell.modifier.contains(Modifier::UNDERLINED) })
    );
}

#[test]
fn quit_confirmation_uses_ascii_frame_in_ascii_mode() {
    let mut view = View::new(true, DashboardTheme::default());
    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    assert!(buffer.content().iter().all(|cell| cell.symbol().is_ascii()));
    let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(rendered.contains("Are you sure you want to quit?"));
    assert!(rendered.contains("Yes"));
    assert!(rendered.contains("No"));
}

#[test]
fn escape_returns_from_process_details_without_quit_confirmation() {
    let mut view = View::new(false, DashboardTheme::default());
    view.apply(
        Snapshot {
            processes: vec![
                Process::parse("42 (worker) S 1 1 1 0 -1 0 17 0 3 0 24 6 0 0 20 0 2 0 124 36864 3")
                    .unwrap(),
            ],
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Enter.into()),
        Some(true)
    );
    assert!(view.detail);
    assert!(!view.show_quit);
    assert_eq!(view.kill_signal, KillSignal::Kill);
    assert_eq!(view.detail_focus, DetailFocus::Signal);
    assert_eq!(view.signal_status, None);

    assert_eq!(
        super::apply_key(&mut view, KeyCode::Enter.into()),
        Some(true)
    );
    assert!(view.signal_menu_open);
    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    assert!(view.detail);
    assert!(!view.signal_menu_open);
    assert!(!view.show_quit);

    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    assert!(!view.detail);
    assert!(!view.show_quit);

    assert_eq!(super::apply_key(&mut view, KeyCode::Esc.into()), Some(true));
    assert!(view.show_quit);
}

#[test]
fn detail_signal_dropdown_defaults_to_sigkill_and_cycles() {
    let mut view = View::new(false, DashboardTheme::default());
    view.apply(
        Snapshot {
            processes: vec![
                Process::parse("42 (worker) S 1 1 1 0 -1 0 17 0 3 0 24 6 0 0 20 0 2 0 124 36864 3")
                    .unwrap(),
            ],
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Enter.into()),
        Some(true)
    );
    assert_eq!(view.kill_signal, KillSignal::Kill);
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Down.into()),
        Some(true)
    );
    assert_eq!(view.kill_signal, KillSignal::Term);
    assert_eq!(super::apply_key(&mut view, KeyCode::Up.into()), Some(true));
    assert_eq!(view.kill_signal, KillSignal::Kill);
    assert_eq!(super::apply_key(&mut view, KeyCode::Up.into()), Some(true));
    assert_eq!(view.kill_signal, KillSignal::Usr2);

    assert_eq!(super::apply_key(&mut view, KeyCode::Tab.into()), Some(true));
    assert_eq!(view.detail_focus, DetailFocus::Send);
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Down.into()),
        Some(false)
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Right.into()),
        Some(true)
    );
    assert_eq!(view.detail_focus, DetailFocus::Signal);
}

#[test]
fn process_details_are_aligned_colored_and_have_signal_controls() {
    use ratatui::style::{Color, Modifier};

    let theme = DashboardTheme::default();
    let mut process =
        Process::parse("4242 (worker) S 1 1 1 0 -1 0 17 0 3 0 24 6 0 0 20 0 2 0 124 36864 3")
            .unwrap();
    process.io = Some(super::model::Io {
        logical: (4096, 8192),
        network: Some((1024, 2048)),
    });
    let mut view = View::new(false, theme);
    view.apply(
        Snapshot {
            processes: vec![process],
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Enter.into()),
        Some(true)
    );

    let draw = |view: &View| {
        let mut terminal = Terminal::new(TestBackend::new(108, 30)).unwrap();
        terminal.draw(|frame| render(frame, view)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rows: Vec<String> = buffer
            .content()
            .chunks(108)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        (buffer, rows)
    };
    let find_row_col = |rows: &[String], needle: &str| {
        let (row, text) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle}"));
        let byte = text.find(needle).unwrap();
        (row, text[..byte].chars().count())
    };

    let (buffer, rows) = draw(&view);
    let value_column = |row: &str, label: &str| {
        let byte = row.find(label).unwrap() + label.len();
        let spaces = row[byte..].chars().take_while(|ch| *ch == ' ').count();
        row[..byte].chars().count() + spaces
    };
    let (pid_row, pid_col) = find_row_col(&rows, "PID:");
    let (ppid_row, _) = find_row_col(&rows, "PPID:");
    assert_ne!(pid_row, ppid_row);
    assert_eq!(
        value_column(&rows[pid_row], "PID:"),
        value_column(&rows[ppid_row], "PPID:"),
        "values align under labels"
    );
    let pid_value_col = value_column(&rows[pid_row], "PID:");
    assert!(
        rows[pid_row][rows[pid_row].find("PID:").unwrap() + 4..]
            .trim_start()
            .starts_with("4242")
    );
    assert_eq!(
        buffer[(pid_col as u16, pid_row as u16)].fg,
        theme.success[1]
    );
    assert_eq!(buffer[(pid_value_col as u16, pid_row as u16)].fg, theme.fg);
    let (signal_row, signal_col) = find_row_col(&rows, "Signal:");
    assert_eq!(
        buffer[(signal_col as u16, signal_row as u16)].fg,
        theme.success[1]
    );
    assert!(rows[signal_row].contains("SIGKILL (9)"));

    let (send_row, send_col) = find_row_col(&rows, "Send");
    assert_eq!(
        buffer[(send_col as u16, send_row as u16)].bg,
        Color::Indexed(246)
    );

    assert_eq!(super::apply_key(&mut view, KeyCode::Tab.into()), Some(true));
    let (buffer, rows) = draw(&view);
    let (send_row, send_col) = find_row_col(&rows, "Send");
    let send_cell = &buffer[(send_col as u16, send_row as u16)];
    assert_eq!(send_cell.bg, Color::Indexed(205));
    assert!(send_cell.modifier.contains(Modifier::UNDERLINED));

    assert_eq!(super::apply_key(&mut view, KeyCode::Tab.into()), Some(true));
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Enter.into()),
        Some(true)
    );
    let (_, rows) = draw(&view);
    let rendered = rows.concat();
    for label in ["SIGKILL (9)", "SIGTERM (15)", "SIGUSR1", "SIGUSR2"] {
        assert!(rendered.contains(label), "missing dropdown item {label}");
    }
}

#[test]
fn detail_ascii_render_has_ascii_controls() {
    let mut view = View::new(true, DashboardTheme::default());
    view.apply(
        Snapshot {
            processes: vec![
                Process::parse("42 (worker) S 1 1 1 0 -1 0 17 0 3 0 24 6 0 0 20 0 2 0 124 36864 3")
                    .unwrap(),
            ],
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Enter.into()),
        Some(true)
    );
    assert_eq!(
        super::apply_key(&mut view, KeyCode::Enter.into()),
        Some(true)
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| render(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    assert!(buffer.content().iter().all(|cell| cell.symbol().is_ascii()));
    let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(rendered.contains("Signal:"));
    assert!(rendered.contains("SIGKILL (9)"));
    assert!(rendered.contains("Send"));
}

#[test]
fn signal_send_reports_success_and_failure() {
    let pid = std::process::id();
    let process = Process::parse(&format!(
        "{pid} (rtop-test) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 0 20 0 1 0 42 4096 1"
    ))
    .unwrap();
    let mut view = View::new(false, DashboardTheme::default());
    view.apply(
        Snapshot {
            processes: vec![process],
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    view.open_detail();
    view.kill_signal = KillSignal::Cont;
    view.send_selected_signal();
    assert_eq!(
        view.signal_status,
        Some(SignalStatus::Sent {
            pid,
            signal: KillSignal::Cont
        })
    );

    let missing =
        Process::parse("2147483647 (missing) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 0 20 0 1 0 42 4096 1")
            .unwrap();
    view.apply(
        Snapshot {
            processes: vec![missing],
            ..Snapshot::default()
        },
        Duration::ZERO,
    );
    view.open_detail();
    view.send_selected_signal();
    assert!(matches!(view.signal_status, Some(SignalStatus::Failed(_))));
}

#[test]
fn renders_a_compact_ascii_monitor_without_missing_numbers_as_zero() {
    let mut view = View::new(true, DashboardTheme::default());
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
