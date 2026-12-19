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
                println!("Select a process and press t for DTrace. Live capture requires root.");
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
    view.trace.report = trace;
    let mut terminal = ratatui::try_init()?;
    let result = (|| {
        let interval = Duration::from_secs(1);
        view.apply(model::snapshot(Path::new("/proc"))?, Duration::ZERO);
        let mut refreshed = Instant::now();
        let mut dirty = true;
        loop {
            if dirty {
                crossterm::queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
                let draw = terminal.draw(|frame| render(frame, &view)).map(|_| ());
                let flush = crossterm::execute!(terminal.backend_mut(), EndSynchronizedUpdate);
                draw?;
                flush?;
                dirty = false;
            }
            let timeout = if view.trace.running() {
                Duration::from_millis(25)
            } else {
                interval.saturating_sub(refreshed.elapsed())
            };
            if poll_input(timeout)? {
                match event::read()? {
                    Event::Resize(_, _) => dirty = true,
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        let Some(changed) = apply_key(&mut view, key) else {
                            return Ok(());
                        };
                        dirty = changed;
                    }
                    _ => {}
                }
            }
            dirty |= view.trace.update();
            if !view.trace.running() && refreshed.elapsed() >= interval {
                let snapshot = model::snapshot(Path::new("/proc"))?;
                let now = Instant::now();
                view.apply(snapshot, now.duration_since(refreshed));
                refreshed = now;
                dirty = true;
            }
        }
    })();
    ratatui::restore();
    result
}

fn poll_input(timeout: Duration) -> io::Result<bool> {
    #[cfg(target_os = "ravenbsd")]
    {
        // Raven libc rechecks the TTY every millisecond during a blocking poll.
        // Keep the readiness probe short and bound idle wakeups ourselves.
        let started = Instant::now();
        if event::poll(timeout.min(Duration::from_millis(2)))? {
            return Ok(true);
        }
        std::thread::sleep(
            timeout
                .min(Duration::from_millis(25))
                .saturating_sub(started.elapsed()),
        );
        Ok(false)
    }
    #[cfg(not(target_os = "ravenbsd"))]
    event::poll(timeout)
}

fn apply_key(view: &mut View, key: KeyEvent) -> Option<bool> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return None;
    }
    if view.filtering {
        return Some(edit_filter(view, key));
    }
    if view.show_trace {
        return match key.code {
            KeyCode::Char('q') => None,
            KeyCode::Char('t') | KeyCode::Esc => {
                view.show_trace = false;
                Some(true)
            }
            _ => Some(apply_trace_key(view, key.code)),
        };
    }
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return None,
        KeyCode::Char('/') => view.filtering = true,
        KeyCode::Char('c') => view.sort_by(Sort::Cpu),
        KeyCode::Char('m') => view.sort_by(Sort::Memory),
        KeyCode::Char('p') => view.sort_by(Sort::Pid),
        KeyCode::Char('n') => view.sort_by(Sort::Name),
        KeyCode::Char('x') => view.sort_by(Sort::Network),
        KeyCode::Char('i') => view.sort_by(Sort::Io),
        KeyCode::Char('g') => view.line_chart = !view.line_chart,
        KeyCode::Char('t') => view.show_trace = true,
        KeyCode::Enter => view.detail = !view.detail,
        KeyCode::Down => return Some(view.select_delta(1)),
        KeyCode::Up => return Some(view.select_delta(-1)),
        _ => return Some(false),
    }
    Some(true)
}

fn apply_trace_key(view: &mut View, code: KeyCode) -> bool {
    match code {
        KeyCode::Enter => {
            let target = view
                .selected_process()
                .map(|p| (p.pid, p.start, p.command.clone()));
            view.trace.start_or_stop(target);
        }
        KeyCode::Char('d') => view.trace.duration(),
        KeyCode::Char('f') => view.trace.toggle_follow(),
        KeyCode::Char('v') => view.trace.next_tab(),
        KeyCode::Char('s') if !view.trace.running() => view.trace.save(),
        KeyCode::Char('[') => view.trace.move_request(-1),
        KeyCode::Char(']') => view.trace.move_request(1),
        KeyCode::Up => view.trace.scroll(-1),
        KeyCode::Down => view.trace.scroll(1),
        _ => return false,
    }
    true
}

fn edit_filter(view: &mut View, key: KeyEvent) -> bool {
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => {
            view.filter.clear();
            view.filtering = false;
        }
        (KeyCode::Enter, _) => view.filtering = false,
        // Crossterm decodes the Raven keyboard's 0x08 Backspace as Ctrl+H.
        (KeyCode::Backspace, _) | (KeyCode::Char('h'), KeyModifiers::CONTROL) => {
            if view.filter.pop().is_none() {
                return false;
            }
        }
        (KeyCode::Char(ch), modifiers)
            if !modifiers.contains(KeyModifiers::CONTROL) && view.filter.len() < 128 =>
        {
            view.filter.push(ch);
        }
        _ => return false,
    }
    view.select_delta(0);
    true
}
