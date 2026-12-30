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
use ui::{DetailFocus, QuitChoice, Sort, View, render};

#[cfg(test)]
use model::{Cpu, Process, Snapshot};

#[cfg(test)]
#[path = "monitor_ut.rs"]
mod tests;

fn sample_delay(seconds: Option<String>) -> io::Result<Duration> {
    seconds
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|s| *s > 0)
        .map(|s| Duration::from_secs(u64::from(s)))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "-d needs positive whole seconds",
            )
        })
}

fn sample_interval(delay: Duration, tracing: bool) -> Duration {
    // Keep sampling the traced workload even during a short capture.
    if tracing {
        Duration::from_secs(1)
    } else {
        delay
    }
}

fn main() -> io::Result<()> {
    let mut ascii = std::env::var("TERM").is_ok_and(|term| term == "dumb");
    let mut once = false;
    let mut delay = Duration::from_secs(2);
    let mut trace_log = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ascii" => ascii = true,
            "--unicode" => ascii = false,
            "--once" => once = true,
            "-d" => delay = sample_delay(args.next())?,
            "--trace-log" => {
                let path = args.next().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--trace-log needs a file")
                })?;
                trace_log = Some(path);
            }
            "-h" | "--help" => {
                println!(
                    "Usage: rtop [--ascii | --unicode] [--once] [-d SECONDS] [--trace-log FILE]"
                );
                println!("Refresh every 2 seconds by default, every second during live capture.");
                println!("Select a process and press t for DTrace. Live capture requires root.");
                return Ok(());
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected --ascii, --unicode, --once, -d or --trace-log",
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
        let theme_interval = Duration::from_secs(5);
        let mut buffer = String::new();
        view.apply(
            model::sample(Path::new("/proc"), &mut buffer)?,
            Duration::ZERO,
        );
        let mut refreshed = Instant::now();
        let mut last_theme_poll = Instant::now();
        let mut theme_stamp = theme::source_stamp();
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
            let interval = sample_interval(delay, view.trace.running());
            let mut timeout = interval.saturating_sub(refreshed.elapsed());
            if view.trace.running() {
                timeout = timeout.min(Duration::from_millis(100));
            }
            // Raven libc now waits on the PTY input event and the resize
            // pipe together. Let the next refresh or trace update set the deadline.
            match event::poll(timeout) {
                Ok(true) => match event::read() {
                    Ok(Event::Resize(_, _)) => dirty = true,
                    Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                        let Some(changed) = apply_key(&mut view, key) else {
                            return Ok(());
                        };
                        dirty = changed;
                    }
                    Ok(_) => {}
                    Err(error) if terminal_hangup(&error) => return Ok(()),
                    Err(error) => return Err(error),
                },
                Ok(false) => {}
                Err(error) if terminal_hangup(&error) => return Ok(()),
                Err(error) => return Err(error),
            }
            if last_theme_poll.elapsed() >= theme_interval {
                last_theme_poll = Instant::now();
                let stamp = theme::source_stamp();
                if stamp != theme_stamp {
                    theme_stamp = stamp;
                    view.set_theme(theme::DashboardTheme::load());
                    dirty = true;
                }
            }
            dirty |= view.trace.update();
            // Do not suspend the measured workload while a capture is active.
            // The recording worker already holds the original PID/start pair.
            if refreshed.elapsed() >= sample_interval(delay, view.trace.running()) {
                let snapshot = model::sample(Path::new("/proc"), &mut buffer)?;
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

fn terminal_hangup(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
    )
}

fn apply_key(view: &mut View, key: KeyEvent) -> Option<bool> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return None;
    }
    if view.show_quit {
        return apply_quit_key(view, key);
    }
    if view.filtering {
        return Some(edit_filter(view, key));
    }
    if view.show_trace {
        return match key.code {
            KeyCode::Char('q') => {
                view.open_quit();
                Some(true)
            }
            KeyCode::Char('t') | KeyCode::Esc => {
                view.show_trace = false;
                Some(true)
            }
            _ => Some(apply_trace_key(view, key.code)),
        };
    }
    if view.detail {
        return apply_detail_key(view, key);
    }
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => {
            view.open_quit();
        }
        KeyCode::Char('/') => view.filtering = true,
        KeyCode::Char('c') => view.sort_by(Sort::Cpu),
        KeyCode::Char('m') => view.sort_by(Sort::Memory),
        KeyCode::Char('p') => view.sort_by(Sort::Pid),
        KeyCode::Char('n') => view.sort_by(Sort::Name),
        KeyCode::Char('x') => view.sort_by(Sort::Network),
        KeyCode::Char('i') => view.sort_by(Sort::Io),
        KeyCode::Char('g') => view.line_chart = !view.line_chart,
        KeyCode::Char('t') => view.show_trace = true,
        KeyCode::Enter => view.open_detail(),
        KeyCode::Down => return Some(view.select_delta(1)),
        KeyCode::Up => return Some(view.select_delta(-1)),
        _ => return Some(false),
    }
    Some(true)
}

fn apply_detail_key(view: &mut View, key: KeyEvent) -> Option<bool> {
    match key.code {
        KeyCode::Char('q') => {
            view.open_quit();
            Some(true)
        }
        KeyCode::Esc => {
            if view.signal_menu_open {
                view.signal_menu_open = false;
            } else {
                view.close_detail();
            }
            Some(true)
        }
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
            view.signal_menu_open = false;
            view.detail_focus = match view.detail_focus {
                DetailFocus::Signal => DetailFocus::Send,
                DetailFocus::Send => DetailFocus::Signal,
            };
            Some(true)
        }
        KeyCode::Up | KeyCode::Down => {
            if view.detail_focus == DetailFocus::Signal {
                view.cycle_signal(if key.code == KeyCode::Up { -1 } else { 1 });
                Some(true)
            } else {
                Some(false)
            }
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            match view.detail_focus {
                DetailFocus::Signal => view.signal_menu_open = !view.signal_menu_open,
                DetailFocus::Send => {
                    view.signal_menu_open = false;
                    view.send_selected_signal();
                }
            }
            Some(true)
        }
        _ => Some(false),
    }
}

fn apply_quit_key(view: &mut View, key: KeyEvent) -> Option<bool> {
    match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => {
            view.show_quit = false;
            None
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Char('q') | KeyCode::Esc => {
            view.show_quit = false;
            Some(true)
        }
        KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
            view.quit_choice = match view.quit_choice {
                QuitChoice::Yes => QuitChoice::No,
                QuitChoice::No => QuitChoice::Yes,
            };
            Some(true)
        }
        KeyCode::Enter => {
            view.show_quit = false;
            match view.quit_choice {
                QuitChoice::Yes => None,
                QuitChoice::No => Some(true),
            }
        }
        _ => Some(false),
    }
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
