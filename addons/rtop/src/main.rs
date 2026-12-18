// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

mod model;
mod theme;
mod trace;
mod ui;

use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
};
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};
use ui::{Sort, View, render};

#[cfg(test)]
use model::{Cpu, Process, Snapshot};

#[cfg(test)]
#[path = "monitor_ut.rs"]
mod tests;

fn main() -> io::Result<()> {
    let mut ascii = std::env::var("TERM").is_ok_and(|term| term == "dumb");
    let mut once = false;
    let mut trace_log = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ascii" => ascii = true,
            "--unicode" => ascii = false,
            "--once" => once = true,
            "--trace-log" => {
                let path = args.next().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--trace-log needs a file")
                })?;
                trace_log = Some(path);
            }
            "-h" | "--help" => {
                println!("Usage: rtop [--ascii | --unicode] [--once] [--trace-log FILE]");
                return Ok(());
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected --ascii, --unicode, --once or --trace-log",
                ));
            }
        }
    }
    let trace = trace_log
        .map(|path| trace::load(Path::new(&path)))
        .transpose()?;
    if once {
        let snapshot = model::snapshot(Path::new("/proc"))?;
        let count = snapshot.processes.len();
        let cores = snapshot.cpus.len().saturating_sub(1);
        println!("rtop: {count} processes, {cores} CPUs");
        return Ok(());
    }
    let mut view = View::new(ascii, theme::DashboardTheme::load());
    view.trace = trace;
    let mut terminal = ratatui::try_init()?;
    let result = (|| {
        let interval = Duration::from_secs(1);
        let mut refreshed = Instant::now();
        view.apply(model::snapshot(Path::new("/proc"))?, Duration::ZERO);
        loop {
            crossterm::queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
            let draw = terminal.draw(|frame| render(frame, &view)).map(|_| ());
            let flush = crossterm::execute!(terminal.backend_mut(), EndSynchronizedUpdate);
            draw?;
            flush?;
            if event::poll(interval.saturating_sub(refreshed.elapsed()))?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    return Ok(());
                }
                if view.filtering {
                    edit_filter(&mut view, key);
                } else {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                        KeyCode::Char('/') => view.filtering = true,
                        KeyCode::Char('c') => view.sort_by(Sort::Cpu),
                        KeyCode::Char('m') => view.sort_by(Sort::Memory),
                        KeyCode::Char('p') => view.sort_by(Sort::Pid),
                        KeyCode::Char('n') => view.sort_by(Sort::Name),
                        KeyCode::Char('x') => view.sort_by(Sort::Network),
                        KeyCode::Char('i') => view.sort_by(Sort::Io),
                        KeyCode::Char('g') => view.line_chart = !view.line_chart,
                        KeyCode::Char('t') if view.trace.is_some() => {
                            view.show_trace = !view.show_trace
                        }
                        KeyCode::Enter => view.detail = !view.detail,
                        KeyCode::Down => view.select_delta(1),
                        KeyCode::Up => view.select_delta(-1),
                        _ => {}
                    }
                }
            }
            if refreshed.elapsed() >= interval {
                let snapshot = model::snapshot(Path::new("/proc"))?;
                let now = Instant::now();
                view.apply(snapshot, now.duration_since(refreshed));
                refreshed = now;
            }
        }
    })();
    ratatui::restore();
    result
}

fn edit_filter(view: &mut View, key: KeyEvent) {
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => {
            view.filter.clear();
            view.filtering = false;
        }
        (KeyCode::Enter, _) => view.filtering = false,
        // Crossterm decodes the Raven keyboard's 0x08 Backspace as Ctrl+H.
        (KeyCode::Backspace, _) | (KeyCode::Char('h'), KeyModifiers::CONTROL) => {
            view.filter.pop();
        }
        (KeyCode::Char(ch), modifiers)
            if !modifiers.contains(KeyModifiers::CONTROL) && view.filter.len() < 128 =>
        {
            view.filter.push(ch);
        }
        _ => {}
    }
    view.select_delta(0);
}
