// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Library surface for host preview tooling; the interactive executable remains `rtop`.

#![allow(dead_code)]

pub mod model;
pub mod theme;
pub mod trace;
pub mod ui;

use std::collections::BTreeMap;
use std::time::Duration;

use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::{Terminal, TerminalOptions, Viewport};

use model::{Cpu, Io, Process, Snapshot};
use theme::DashboardTheme;
use ui::View;

/// Render a representative dashboard frame through the real rtop renderer into terminal bytes.
///
/// The preview tool feeds these exact ANSI bytes through `raven-fb::TextConsole`, so the
/// resulting framebuffer pixels come from the production renderer rather than a lookalike.
pub fn preview_ansi_frame(width: u16, height: u16, ascii: bool) -> Vec<u8> {
    let area = Rect::new(0, 0, width, height);
    let mut backend = CrosstermBackend::new(Vec::new());
    crossterm::execute!(
        backend,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::cursor::Hide,
        BeginSynchronizedUpdate
    )
    .expect("preview terminal setup");

    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Fixed(area),
        },
    )
    .expect("preview terminal");
    let mut view = View::new(ascii, DashboardTheme::default());

    let make_cpus = |step: usize| -> Vec<Cpu> {
        let mut lines = Vec::new();
        let total_busy = 120 + step * 90;
        let total_idle = 880 - step * 40;
        lines.push(format!("cpu  {total_busy} 0 0 {total_idle} 0 0 0 0 0"));
        for index in 0..4 {
            let busy = 40 + index * 30 + step * (45 + index * 10);
            let idle = 900usize.saturating_sub(busy);
            lines.push(format!("cpu{index}  {busy} 0 20 {idle} 0 0 0 0 0"));
        }
        lines
            .iter()
            .map(|line| Cpu::parse(line).expect("preview cpu"))
            .collect()
    };
    let first_cpus = make_cpus(0);
    let second_cpus = make_cpus(1);

    let mut process_lines = [
        "1 (init) S 0 1 1 0 -1 0 0 0 0 0 4 2 0 0 20 0 1 0 10 4096 128",
        "42 (netd) S 1 42 42 0 -1 0 0 0 0 0 30 6 0 0 20 0 3 0 90 16384 512",
        "57 (getty) S 1 57 57 0 -1 0 0 0 0 0 8 2 0 0 20 0 1 0 120 8192 192",
        "61 (rtop) R 1 61 61 0 -1 0 0 0 0 0 44 9 0 0 20 0 4 0 180 32768 768",
        "88 (brush) S 61 88 88 0 -1 0 0 0 0 0 12 3 0 0 20 0 1 0 240 12288 256",
    ]
    .into_iter()
    .map(|line| Process::parse(line).expect("preview process"))
    .collect::<Vec<_>>();
    if let Some(netd) = process_lines.get_mut(1) {
        netd.io = Some(Io {
            logical: (120_000, 40_000),
            network: Some((800_000, 1_500_000)),
        });
    }
    if let Some(rtop) = process_lines.get_mut(3) {
        rtop.io = Some(Io {
            logical: (90_000, 12_000),
            network: Some((42_000, 120_000)),
        });
    }
    let mut net = BTreeMap::new();
    net.insert("eth0".to_owned(), (800_000u64, 1_500_000u64));
    let first = Snapshot {
        cpus: first_cpus,
        processes: process_lines.clone(),
        memory: Some((8_192 * 1024 * 1024, 3_100 * 1024 * 1024)),
        load: Some([0.42, 0.31, 0.28]),
        uptime: Some(184_500),
        net: net.clone(),
        root_disk: Some((64 * 1024 * 1024 * 1024, 18 * 1024 * 1024 * 1024)),
    };
    view.apply(first, Duration::ZERO);

    let mut second_processes = process_lines;
    if let Some(netd) = second_processes.get_mut(1)
        && let Some(io) = netd.io.as_mut()
    {
        io.logical = (160_000, 60_000);
        io.network = Some((900_000, 1_720_000));
    }
    if let Some(rtop) = second_processes.get_mut(3)
        && let Some(io) = rtop.io.as_mut()
    {
        io.logical = (112_000, 18_000);
        io.network = Some((84_000, 240_000));
    }
    let mut second_net = BTreeMap::new();
    second_net.insert("eth0".to_owned(), (900_000u64, 1_720_000u64));
    let second = Snapshot {
        cpus: second_cpus,
        processes: second_processes,
        memory: Some((8_192 * 1024 * 1024, 3_320 * 1024 * 1024)),
        load: Some([0.55, 0.43, 0.35]),
        uptime: Some(184_501),
        net: second_net,
        root_disk: Some((
            64 * 1024 * 1024 * 1024,
            18 * 1024 * 1024 * 1024 + 48 * 1024 * 1024,
        )),
    };
    view.apply(second, Duration::from_secs(1));

    terminal
        .draw(|frame| ui::render(frame, &view))
        .expect("preview draw");
    crossterm::execute!(terminal.backend_mut(), EndSynchronizedUpdate).expect("preview sync end");
    terminal.backend().writer().clone()
}
