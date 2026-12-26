// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Interactive crossterm/ratatui event loop.

use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEventKind};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};

use crate::app::App;
use crate::render;

/// Run the interactive TUI until the user quits.
pub fn run(mut app: App) -> io::Result<()> {
    let mut terminal = ratatui::try_init()?;
    let result = (|| -> io::Result<()> {
        let mut dirty = true;
        let mut last_registry_poll = Instant::now();
        let mut last_theme_poll = Instant::now();
        loop {
            if dirty {
                crossterm::queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
                let draw = terminal
                    .draw(|frame| {
                        let area = frame.area();
                        render::draw(area, frame.buffer_mut(), &mut app);
                    })
                    .map(|_| ());
                let flush = crossterm::execute!(terminal.backend_mut(), EndSynchronizedUpdate);
                draw?;
                flush?;
                dirty = false;
            }
            match event::poll(Duration::from_millis(400)) {
                Ok(true) => match event::read() {
                    Ok(Event::Resize(_, _)) => dirty = true,
                    Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                        if !app.handle_key(key) {
                            return Ok(());
                        }
                        dirty = true;
                    }
                    Ok(_) => {}
                    Err(error) if terminal_hangup(&error) => return Ok(()),
                    Err(error) => return Err(error),
                },
                Ok(false) => {}
                Err(error) if terminal_hangup(&error) => return Ok(()),
                Err(error) => return Err(error),
            }
            if app.tick() {
                dirty = true;
            }
            if last_theme_poll.elapsed() >= Duration::from_secs(1) {
                last_theme_poll = Instant::now();
                if app.poll_theme_file() {
                    dirty = true;
                }
            }
            if last_registry_poll.elapsed() >= Duration::from_secs(10) {
                last_registry_poll = Instant::now();
                if app.poll_registry() {
                    dirty = true;
                }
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

#[cfg(test)]
#[path = "runtime_ut.rs"]
mod tests;
