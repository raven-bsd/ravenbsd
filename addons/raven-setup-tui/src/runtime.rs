// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Interactive crossterm/ratatui event loop.

use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};

use crate::app::{App, Screen};
use crate::render;

fn adjust([level, mute]: [u8; 2], key: KeyCode) -> [u8; 2] {
    match key {
        KeyCode::Left | KeyCode::Down => [level.saturating_sub(5), mute],
        KeyCode::Right | KeyCode::Up => [(level + 5).min(100), mute],
        KeyCode::Char('m' | 'M') => [level, mute ^ 1],
        _ => [level, mute],
    }
}

fn master(value: Option<[u8; 2]>) -> io::Result<[u8; 2]> {
    let mut command = std::process::Command::new("/usr/bin/mixer");
    command.arg("master");
    if let Some([level, mute]) = value {
        command.args([level.to_string(), mute.to_string()]);
    }
    let output = command.output()?;
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout);
        if let Some((a, b)) = text.trim().split_once(' ')
            && let (Ok(level @ 0..=100), Ok(mute @ 0..=1)) = (a.parse(), b.parse())
        {
            return Ok([level, mute]);
        }
    }
    Err(io::Error::other("Master control unavailable"))
}

fn save_master(value: [u8; 2]) -> io::Result<()> {
    use std::io::Write;
    let temp = format!("/etc/audio.master.{}", std::process::id());
    let mut file = std::fs::File::create_new(&temp)?;
    let result = file
        .write_all(&value)
        .and_then(|_| file.sync_all())
        .and_then(|_| std::fs::rename(&temp, "/etc/audio.master"));
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

#[derive(Default)]
struct Sound {
    value: Option<[u8; 2]>,
    message: String,
}

impl Sound {
    fn key(&mut self, key: KeyCode) -> io::Result<()> {
        self.message.clear();
        if let Some(value) = self.value {
            match key {
                KeyCode::Char('s' | 'S') | KeyCode::Enter => {
                    save_master(value)?;
                    self.message = "Saved".into();
                }
                KeyCode::Char('t' | 'T') => {
                    if !std::process::Command::new("/usr/bin/beep")
                        .args(["-d", "300"])
                        .output()?
                        .status
                        .success()
                    {
                        return Err(io::Error::other("Test tone failed"));
                    }
                }
                _ => {
                    let next = adjust(value, key);
                    if next != value {
                        self.value = Some(master(Some(next))?);
                    }
                }
            }
        } else {
            self.value = Some(master(None)?);
        }
        Ok(())
    }

    fn draw(&self, frame: &mut ratatui::Frame<'_>) {
        use ratatui::layout::{Constraint, Flex, Layout};
        use ratatui::widgets::{Block, Clear, Paragraph};
        let [row] = Layout::vertical([Constraint::Length(8)])
            .flex(Flex::Center)
            .areas(frame.area());
        let [area] = Layout::horizontal([Constraint::Length(54)])
            .flex(Flex::Center)
            .areas(row);
        let slider = match self.value {
            Some([level, mute]) => {
                let n = usize::from(level / 5);
                format!(
                    " Master [{}{}] {level:3}% {}",
                    "#".repeat(n),
                    "-".repeat(20 - n),
                    if mute == 1 { "MUTED" } else { "" }
                )
            }
            None => " Master unavailable".into(),
        };
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(format!(
                "\n{slider}\n\n ←/→ Volume   M Mute   T Test   S Save   Esc Back\n {}",
                self.message
            ))
            .block(Block::bordered().title(" Sound ")),
            area,
        );
    }
}

/// Run the interactive TUI until the user quits.
pub fn run(mut app: App) -> io::Result<()> {
    let mut terminal = ratatui::try_init()?;
    let result = (|| -> io::Result<()> {
        let mut dirty = true;
        let mut sound: Option<Sound> = None;
        let mut last_registry_poll = Instant::now();
        let mut last_theme_poll = Instant::now();
        loop {
            if dirty {
                crossterm::queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
                let draw = terminal
                    .draw(|frame| {
                        let area = frame.area();
                        render::draw(area, frame.buffer_mut(), &mut app);
                        if let Some(panel) = &sound {
                            panel.draw(frame);
                        }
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
                        if sound.is_none()
                            && app.overlay().is_none()
                            && matches!(app.screen(), Screen::Browser)
                            && key.code == KeyCode::Char('s')
                            && key.modifiers.is_empty()
                        {
                            sound = Some(Sound::default());
                        }
                        if let Some(panel) = &mut sound {
                            if key.code == KeyCode::Esc
                                || (key.code == KeyCode::Char('c')
                                    && key.modifiers.contains(KeyModifiers::CONTROL))
                            {
                                sound = None;
                            } else if let Err(error) = panel.key(key.code) {
                                panel.message = error.to_string();
                            }
                        } else if !app.handle_key(key) {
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
